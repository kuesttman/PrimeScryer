import * as React from "react";
import {
  ChevronRight,
  CircleCheck,
  Hourglass,
  ListTodo,
  RefreshCw,
  TriangleAlert,
  type LucideIcon,
} from "lucide-react";
import { Link } from "react-router";

import type { ViewId } from "@/components/root/types";
import { DashboardPanel } from "@/components/views/dashboard/dashboard-panel";
import { Button } from "@/components/ui/button";
import { IconButton } from "@/components/ui/icon-button";
import { Progress } from "@/components/ui/progress";
import { Skeleton } from "@/components/ui/skeleton";
import { useTranslate } from "@/lib/context/translate-context";
import { facetById } from "@/lib/facets/registry";
import { facetPillStyle, facetStyle } from "@/lib/facets/style";
import { jobRunDisplayName } from "@/lib/i18n/native-jobs";
import type { Facet } from "@/lib/types";
import { cn } from "@/lib/utils";
import {
  SERVICE_NAME_KEYS,
  type ServiceKey,
} from "@/lib/utils/activity-services";
import { formatCompactAge } from "@/lib/utils/dashboard";
import type { DashboardPanelState } from "@/lib/utils/dashboard-refresh";
import {
  opsIdentifiedPercent,
  opsScanCountsAreAPart,
  type OpsCoverage,
  type OpsQueueItem,
  type OpsQueueKind,
  type OpsRunning,
  type OpsSeverity,
  type OpsSubject,
} from "@/lib/utils/operations-center";
import { buildViewPath } from "@/lib/utils/routing";

/**
 * The reads the block is made of; each loads, fails and retries on its own.
 * `jobs` is the activity every viewer may read; `system` is what system
 * settings management guards.
 */
export type OperationsPart =
  "attention" | "jobs" | "system" | "storage" | "catalog";

export type OperationsCenterProps = {
  queue: OpsQueueItem[];
  running: OpsRunning;
  coverage: OpsCoverage[];
  /** A part the viewer may not read is absent, not failed. */
  parts: Partial<Record<OperationsPart, DashboardPanelState>>;
  /** How many catalog sources were checked, when more exist than that. */
  catalogSourcesChecked: number | null;
  onRetry: (part: OperationsPart) => void;
  onRefresh: () => void;
};

const PART_ORDER: readonly OperationsPart[] = [
  "attention",
  "jobs",
  "system",
  "storage",
  "catalog",
];

/** What each part is called when it has to be named, as in a failed read. */
const PART_LABEL_KEYS: Readonly<Record<OperationsPart, string>> = {
  attention: "pendingImports.title",
  jobs: "jobs.title",
  system: "activity.jobs.services.title",
  storage: "dashboard.storage",
  catalog: "settings.catalogSources",
};

type RowCopy = { titleKey: string; hintKey: string };

const ROW_COPY: Readonly<Record<OpsQueueKind, RowCopy>> = {
  servicesFailing: {
    titleKey: "dashboard.ops.servicesFailing",
    hintKey: "dashboard.ops.servicesFailingHint",
  },
  rootsUnreachable: {
    titleKey: "dashboard.ops.rootsUnreachable",
    hintKey: "dashboard.ops.rootsUnreachableHint",
  },
  sourcesFailing: {
    titleKey: "dashboard.ops.sourcesFailing",
    hintKey: "dashboard.ops.sourcesFailingHint",
  },
  scansFailed: {
    titleKey: "dashboard.ops.scansFailed",
    hintKey: "dashboard.ops.scansFailedHint",
  },
  jobsFailed: {
    titleKey: "dashboard.ops.jobsFailed",
    hintKey: "dashboard.ops.jobsFailedHint",
  },
  jobsPaused: {
    titleKey: "dashboard.ops.jobsPaused",
    hintKey: "dashboard.ops.jobsPausedHint",
  },
  manualImports: {
    titleKey: "dashboard.manualImports",
    hintKey: "dashboard.panel.manualImportsDescription",
  },
  requests: {
    titleKey: "nav.requests",
    hintKey: "dashboard.panel.requestsDescription",
  },
  pendingImports: {
    titleKey: "pendingImports.title",
    hintKey: "dashboard.ops.pendingImportsHint",
  },
  uncertainOffers: {
    titleKey: "dashboard.ops.uncertainOffers",
    hintKey: "dashboard.ops.uncertainOffersHint",
  },
};

const GROUPS: readonly {
  severity: OpsSeverity;
  titleKey: string;
  icon: LucideIcon;
  iconClass: string;
}[] = [
  {
    severity: "broken",
    titleKey: "dashboard.ops.groupBroken",
    icon: TriangleAlert,
    iconClass: "text-[var(--scry-danger-text-soft)]",
  },
  {
    severity: "waiting",
    titleKey: "dashboard.ops.groupWaiting",
    icon: Hourglass,
    iconClass: "text-[var(--scry-warning)]",
  },
];

const FOCUS_RING =
  "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--scry-accent-ring)] focus-visible:ring-offset-0";

function facetPath(facet: Facet, section?: "import" | "library"): string {
  const view = facetById(facet)?.viewId as ViewId | undefined;
  return view ? buildViewPath(view, undefined, section) : "/";
}

/** The list each row counts, so the number always leads somewhere. */
function queueItemPath(item: OpsQueueItem): string {
  switch (item.kind) {
    case "servicesFailing":
      return buildViewPath("system");
    case "rootsUnreachable":
      return item.facet
        ? facetPath(item.facet, "library")
        : buildViewPath("system");
    case "sourcesFailing":
    case "uncertainOffers":
      return buildViewPath("settings", "catalogSources");
    case "scansFailed":
      return buildViewPath("system", undefined, undefined, "jobs");
    case "jobsFailed":
    case "jobsPaused":
      return buildViewPath("activity");
    case "manualImports":
      return buildViewPath(
        "activity",
        undefined,
        undefined,
        undefined,
        undefined,
        "import",
      );
    case "requests":
      return buildViewPath("requests");
    case "pendingImports":
      return item.facet ? facetPath(item.facet, "import") : "/";
  }
}

function useSubjectText(): (subject: OpsSubject) => string {
  const t = useTranslate();
  return React.useCallback(
    (subject) => {
      switch (subject.type) {
        case "service": {
          const key = SERVICE_NAME_KEYS[subject.key as ServiceKey];
          return key ? t(key) : subject.key;
        }
        case "facet": {
          const definition = facetById(subject.facet);
          return definition ? t(definition.navLabelKey) : subject.facet;
        }
        case "job":
          return jobRunDisplayName(subject, t);
        case "path":
          return subject.path;
        case "source":
          return subject.name;
      }
    },
    [t],
  );
}

function formatCount(count: number, capped = false): string {
  return `${count.toLocaleString()}${capped ? "+" : ""}`;
}

function FacetPill({ facet }: { facet: Facet }) {
  const t = useTranslate();
  const definition = facetById(facet);
  if (!definition) return null;
  const Icon = definition.icon;
  return (
    <span
      className="inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded px-1 py-px text-[10px] font-medium"
      style={facetPillStyle(facet)}
    >
      <Icon className="h-2.5 w-2.5" aria-hidden="true" />
      {t(definition.navLabelKey)}
    </span>
  );
}

function Age({ isoDate }: { isoDate: string | null }) {
  const age = formatCompactAge(isoDate);
  if (!age) return null;
  return (
    <span
      className="shrink-0 whitespace-nowrap text-[11px] tabular-nums text-[var(--scry-muted2)]"
      title={isoDate ?? undefined}
    >
      {age}
    </span>
  );
}

function QueueRow({ item }: { item: OpsQueueItem }) {
  const t = useTranslate();
  const subjectText = useSubjectText();
  const copy = ROW_COPY[item.kind];
  // A pending-imports row names its library in a pill, and an offers row its
  // source; the other rows list what they count on a line of their own.
  const inlineSubject =
    item.kind === "uncertainOffers" ? (item.subjects[0] ?? null) : null;
  const listed = inlineSubject ? [] : item.subjects;

  return (
    <li>
      <Link
        to={queueItemPath(item)}
        className={cn(
          "grid grid-cols-[3.25rem_minmax(0,1fr)_auto] items-center gap-x-3 px-3 py-2.5 transition-colors hover:bg-[var(--scry-hover)]",
          FOCUS_RING,
        )}
      >
        <span
          className={cn(
            "text-right font-[family-name:var(--font-space-grotesk)] text-[19px] font-bold leading-none tabular-nums",
            item.severity === "broken"
              ? "text-[var(--scry-danger-text)]"
              : "text-[var(--scry-ink2)]",
          )}
        >
          {formatCount(item.count, item.capped)}
        </span>
        <span className="flex min-w-0 flex-col gap-0.5">
          <span className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5">
            <span className="min-w-0 text-[13px] font-semibold text-[var(--scry-ink2)]">
              {t(copy.titleKey)}
            </span>
            {item.kind === "pendingImports" && item.facet ? (
              <FacetPill facet={item.facet} />
            ) : null}
            {inlineSubject ? (
              <span className="min-w-0 truncate rounded bg-[var(--scry-chip)] px-1.5 py-px text-[11px] text-[var(--scry-text2)]">
                {subjectText(inlineSubject)}
              </span>
            ) : null}
          </span>
          <span className="text-[12px] leading-snug text-[var(--scry-muted)]">
            {t(copy.hintKey, {
              total: (item.total ?? 0).toLocaleString(),
            })}
          </span>
          {listed.length > 0 ? (
            <span className="break-words text-[12px] leading-snug text-[var(--scry-text2)]">
              {listed.map(subjectText).join(", ")}
              {item.moreSubjects > 0 ? `, +${item.moreSubjects}` : ""}
            </span>
          ) : null}
        </span>
        <span className="flex shrink-0 items-center gap-1.5">
          <Age isoDate={item.since} />
          <ChevronRight
            className="h-3.5 w-3.5 text-[var(--scry-muted2)]"
            aria-hidden="true"
          />
        </span>
      </Link>
    </li>
  );
}

/** A part that could not be read: named, with its own retry. */
function PartError({
  part,
  state,
  onRetry,
  className,
}: {
  part: OperationsPart;
  state: DashboardPanelState;
  onRetry: (part: OperationsPart) => void;
  className?: string;
}) {
  const t = useTranslate();
  const name = t(PART_LABEL_KEYS[part]);
  return (
    <div
      role="alert"
      className={cn(
        "flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-[12px]",
        className,
      )}
    >
      <span className="font-semibold text-[var(--scry-ink2)]">{name}</span>
      <span
        className="min-w-0 text-[var(--scry-danger-text)]"
        title={state.error ?? undefined}
      >
        {t("dashboard.ops.partialError")}
      </span>
      <Button
        type="button"
        size="sm"
        variant="secondary"
        className="ml-auto h-7 px-2 text-[12px]"
        // Several parts can fail at once: each button says which it retries.
        aria-label={t("dashboard.ops.retryPart", { part: name })}
        disabled={state.loading}
        onClick={() => onRetry(part)}
      >
        {t("label.retry")}
      </Button>
    </div>
  );
}

function firstLoad(state: DashboardPanelState | undefined): boolean {
  return Boolean(state && !state.ready && !state.error);
}

function Queue({
  queue,
  parts,
  catalogSourcesChecked,
  onRetry,
  onRefresh,
}: Pick<
  OperationsCenterProps,
  "queue" | "parts" | "catalogSourcesChecked" | "onRetry" | "onRefresh"
>) {
  const t = useTranslate();
  const known = PART_ORDER.filter((part) => parts[part]);
  const failed = known.filter((part) => parts[part]?.error);
  const waitingOnFirstLoad = known.some((part) => firstLoad(parts[part]));
  const refreshing = known.some((part) => parts[part]?.loading);
  const settled = !waitingOnFirstLoad && failed.length === 0;

  return (
    <DashboardPanel
      icon={ListTodo}
      title={t("dashboard.ops.queueTitle")}
      count={waitingOnFirstLoad ? null : queue.length}
      bodyClassName="flex flex-col"
      pills={
        <IconButton
          appearance="ghost"
          label={t("label.refresh")}
          className="ml-auto h-6 w-6"
          disabled={refreshing}
          onClick={onRefresh}
        >
          <RefreshCw
            className={cn(
              "h-3.5 w-3.5",
              refreshing && "motion-safe:animate-spin",
            )}
            aria-hidden="true"
          />
        </IconButton>
      }
    >
      <div aria-busy={refreshing} className="flex flex-1 flex-col">
        {GROUPS.map((group) => {
          const rows = queue.filter((item) => item.severity === group.severity);
          if (rows.length === 0) return null;
          const Icon = group.icon;
          const headingId = `ops-queue-${group.severity}`;
          return (
            <div
              key={group.severity}
              role="group"
              aria-labelledby={headingId}
              className="border-b border-border last:border-b-0"
            >
              <h3
                id={headingId}
                className="flex items-center gap-1.5 bg-[var(--scry-inset)] px-3 py-1.5 text-[11.5px] font-medium text-[var(--scry-muted)]"
              >
                <Icon
                  className={cn("h-3.5 w-3.5", group.iconClass)}
                  aria-hidden="true"
                />
                {t(group.titleKey)}
              </h3>
              <ul className="divide-y divide-[var(--scry-line)]">
                {rows.map((item) => (
                  <QueueRow key={item.id} item={item} />
                ))}
              </ul>
            </div>
          );
        })}

        {waitingOnFirstLoad ? (
          <div className="flex flex-col gap-2 p-3" aria-hidden="true">
            <Skeleton className="h-9 w-full rounded-md" />
            {queue.length === 0 ? (
              <Skeleton className="h-9 w-4/5 rounded-md" />
            ) : null}
          </div>
        ) : null}

        {settled && queue.length === 0 ? (
          <p className="flex flex-1 items-center justify-center gap-2 px-3 py-5 text-[13px] text-[var(--scry-text2)]">
            <CircleCheck
              className="h-4 w-4 shrink-0 text-[var(--scry-success-text-soft)]"
              aria-hidden="true"
            />
            {t("dashboard.ops.queueEmpty")}
          </p>
        ) : null}

        {failed.map((part) => (
          <PartError
            key={part}
            part={part}
            state={parts[part] as DashboardPanelState}
            onRetry={onRetry}
            className="border-t border-border px-3 py-2 first:border-t-0"
          />
        ))}

        {catalogSourcesChecked !== null ? (
          <p className="border-t border-border px-3 py-2 text-[11.5px] text-[var(--scry-muted2)]">
            {t("dashboard.ops.sourcesCapped", {
              count: catalogSourcesChecked,
            })}
          </p>
        ) : null}
      </div>
    </DashboardPanel>
  );
}

function RailSection({
  id,
  title,
  hint,
  children,
}: {
  id: string;
  title: string;
  hint?: string;
  children: React.ReactNode;
}) {
  return (
    <section aria-labelledby={id} className="min-w-0">
      <h2 id={id} className="text-[13px] font-semibold text-[var(--scry-ink2)]">
        {title}
      </h2>
      {hint ? (
        <p className="mt-0.5 text-[11.5px] leading-snug text-[var(--scry-muted2)]">
          {hint}
        </p>
      ) : null}
      <div className="mt-1.5 flex flex-col">{children}</div>
    </section>
  );
}

const RAIL_LINK_CLASS = cn(
  "-mx-2 block rounded-md px-2 py-1.5 transition-colors hover:bg-[var(--scry-hover)]",
  FOCUS_RING,
);

type DotTone = "info" | "ok" | "danger" | "warning" | "idle";

const DOT_CLASS: Readonly<Record<DotTone, string>> = {
  info: "bg-[var(--scry-info)]",
  ok: "bg-[var(--scry-success)]",
  danger: "bg-[var(--scry-danger)]",
  warning: "bg-[var(--scry-warning)]",
  idle: "bg-[var(--scry-faint4)]",
};

function RailLine({
  to,
  tone,
  label,
  value,
  valueTone,
  children,
}: {
  to: string;
  tone: DotTone;
  label: string;
  value?: React.ReactNode;
  valueTone?: "warning" | "danger";
  children?: React.ReactNode;
}) {
  return (
    <Link to={to} className={RAIL_LINK_CLASS}>
      <span className="flex min-w-0 items-center gap-2 text-[12.5px]">
        <span
          className={cn("h-1.5 w-1.5 shrink-0 rounded-full", DOT_CLASS[tone])}
          aria-hidden="true"
        />
        <span className="min-w-0 truncate text-[var(--scry-text2)]">
          {label}
        </span>
        {value !== undefined ? (
          <span
            className={cn(
              "ml-auto shrink-0 whitespace-nowrap text-[12px] tabular-nums",
              valueTone === "warning"
                ? "text-[var(--scry-warning-text)]"
                : valueTone === "danger"
                  ? "text-[var(--scry-danger-text)]"
                  : "text-[var(--scry-muted)]",
            )}
          >
            {value}
          </span>
        ) : null}
      </span>
      {children}
    </Link>
  );
}

function Running({
  running,
  parts,
  onRetry,
}: Pick<OperationsCenterProps, "running" | "parts" | "onRetry">) {
  const t = useTranslate();
  const jobs = parts.jobs;
  const system = parts.system;
  const storage = parts.storage;
  const activityPath = buildViewPath("activity");
  const systemPath = buildViewPath("system");

  return (
    <RailSection id="ops-running" title={t("dashboard.ops.runningTitle")}>
      {firstLoad(jobs) ? (
        <div className="flex flex-col gap-2 py-1.5" aria-hidden="true">
          <Skeleton className="h-4 w-full rounded" />
          <Skeleton className="h-4 w-2/3 rounded" />
        </div>
      ) : null}
      {jobs?.error ? (
        <PartError
          part="jobs"
          state={jobs}
          onRetry={onRetry}
          className="py-1.5"
        />
      ) : null}
      {jobs?.ready ? (
        <>
          {running.runs.length === 0 && running.queued === 0 ? (
            <p className="py-1.5 text-[12.5px] text-[var(--scry-muted)]">
              {t("dashboard.ops.runningEmpty")}
            </p>
          ) : null}
          {running.runs.map((run) => {
            const stalledFor = formatCompactAge(run.stalledSince);
            return (
              <RailLine
                key={run.id}
                to={activityPath}
                tone={stalledFor ? "warning" : "info"}
                label={jobRunDisplayName(run, t)}
                value={
                  run.progress ? (
                    t("dashboard.ops.progressOf", {
                      done: run.progress.done.toLocaleString(),
                      total: run.progress.total.toLocaleString(),
                    })
                  ) : (
                    <span title={run.startedAt}>
                      {formatCompactAge(run.startedAt)}
                    </span>
                  )
                }
              >
                {run.progress ? (
                  <Progress
                    aria-label={jobRunDisplayName(run, t)}
                    value={(run.progress.done / run.progress.total) * 100}
                    className="ml-3.5 mt-1 h-1 w-auto bg-[var(--scry-chip)]"
                    indicatorClassName={
                      stalledFor
                        ? "bg-[var(--scry-warning)]"
                        : "bg-[var(--scry-info)]"
                    }
                  />
                ) : null}
                {stalledFor ? (
                  <span className="ml-3.5 mt-1 block text-[11.5px] text-[var(--scry-warning-text)]">
                    {t("dashboard.ops.stalled", { age: stalledFor })}
                  </span>
                ) : null}
              </RailLine>
            );
          })}
          {running.moreRuns > 0 ? (
            <Link
              to={activityPath}
              className={cn(
                RAIL_LINK_CLASS,
                "pl-[1.375rem] text-[12px] tabular-nums text-[var(--scry-muted)]",
              )}
            >
              +{running.moreRuns.toLocaleString()}
            </Link>
          ) : null}
          {running.queued > 0 ? (
            <RailLine
              to={activityPath}
              tone="idle"
              label={t("dashboard.ops.queuedJobs")}
              value={running.queued.toLocaleString()}
            />
          ) : null}
        </>
      ) : null}

      {firstLoad(system) ? (
        <Skeleton className="my-1.5 h-4 w-3/4 rounded" aria-hidden="true" />
      ) : null}
      {system?.error ? (
        <PartError
          part="system"
          state={system}
          onRetry={onRetry}
          className="py-1.5"
        />
      ) : null}
      {system?.ready && running.services && running.services.total > 0 ? (
        <RailLine
          to={systemPath}
          tone={running.services.failing > 0 ? "danger" : "ok"}
          label={t("activity.jobs.services.title")}
          valueTone={running.services.failing > 0 ? "danger" : undefined}
          value={t("dashboard.healthCount", {
            healthy: running.services.total - running.services.failing,
            total: running.services.total,
          })}
        />
      ) : null}

      {firstLoad(storage) ? (
        <Skeleton className="my-1.5 h-4 w-3/4 rounded" aria-hidden="true" />
      ) : null}
      {storage?.error ? (
        <PartError
          part="storage"
          state={storage}
          onRetry={onRetry}
          className="py-1.5"
        />
      ) : null}
      {storage?.ready && running.roots && running.roots.total > 0 ? (
        <RailLine
          to={systemPath}
          tone={running.roots.unreachable > 0 ? "danger" : "ok"}
          label={t("settings.rootFoldersLabel")}
          valueTone={running.roots.unreachable > 0 ? "danger" : undefined}
          value={t("dashboard.healthCount", {
            healthy: running.roots.total - running.roots.unreachable,
            total: running.roots.total,
          })}
        />
      ) : null}
    </RailSection>
  );
}

const percentFormat = new Intl.NumberFormat(undefined, {
  style: "percent",
  maximumFractionDigits: 1,
});

function CoverageRow({ entry }: { entry: OpsCoverage }) {
  const t = useTranslate();
  const definition = facetById(entry.facet);
  if (!definition) return null;
  const Icon = definition.icon;
  const percent = entry.scan ? opsIdentifiedPercent(entry.scan) : null;
  const label = t(definition.navLabelKey);
  const hasUnmatched = Boolean(entry.scan && entry.scan.unmatched > 0);
  // A summary that left more unmatched than it read is not a part of a
  // whole: the line then states the unmatched count alone, with no share.
  const countsAreAPart = Boolean(
    entry.scan && opsScanCountsAreAPart(entry.scan),
  );

  return (
    <Link
      to={
        hasUnmatched ? facetPath(entry.facet, "import") : facetPath(entry.facet)
      }
      className={RAIL_LINK_CLASS}
    >
      <span className="flex min-w-0 items-center gap-1.5 text-[12.5px]">
        <Icon
          className="h-3.5 w-3.5 shrink-0"
          style={{ color: facetStyle(entry.facet).text }}
          aria-hidden="true"
        />
        <span className="min-w-0 truncate font-semibold text-[var(--scry-ink2)]">
          {label}
        </span>
        {percent !== null ? (
          <span className="ml-auto shrink-0 tabular-nums text-[var(--scry-ink2)]">
            {percentFormat.format(percent / 100)}
          </span>
        ) : null}
      </span>
      {entry.scan && percent !== null ? (
        <span
          className="mt-1 flex h-1.5 overflow-hidden rounded-full bg-[var(--scry-chip)]"
          aria-hidden="true"
        >
          <span
            className="h-full"
            style={{
              width: `${percent}%`,
              background: facetStyle(entry.facet).dot,
            }}
          />
          {hasUnmatched ? (
            <span className="h-full min-w-[3px] flex-1 bg-[var(--scry-warning)]" />
          ) : null}
        </span>
      ) : null}
      <span className="mt-1 flex min-w-0 items-baseline gap-2 text-[11.5px] leading-snug text-[var(--scry-muted)]">
        <span className="min-w-0">
          {!entry.scan
            ? t("dashboard.ops.coverageNone")
            : countsAreAPart
              ? t("dashboard.ops.coverageLine", {
                  unmatched: entry.scan.unmatched.toLocaleString(),
                  scanned: entry.scan.scanned.toLocaleString(),
                })
              : t("dashboard.ops.coverageUnmatchedOnly", {
                  unmatched: entry.scan.unmatched.toLocaleString(),
                })}
        </span>
        {entry.scan ? (
          <span className="ml-auto">
            <Age isoDate={entry.scan.oldestCompletedAt} />
          </span>
        ) : null}
      </span>
    </Link>
  );
}

function Coverage({
  coverage,
  parts,
}: Pick<OperationsCenterProps, "coverage" | "parts">) {
  const t = useTranslate();
  // The scans' counts are part of what system settings management guards.
  // Its failed read is already named under "Running now"; with no facet to
  // show there is nothing to head either.
  const system = parts.system;
  if (!system || system.error || (system.ready && coverage.length === 0)) {
    return null;
  }
  return (
    <RailSection
      id="ops-coverage"
      title={t("dashboard.ops.coverageTitle")}
      hint={t("dashboard.ops.coverageHint")}
    >
      {system.ready ? (
        coverage.map((entry) => <CoverageRow key={entry.facet} entry={entry} />)
      ) : (
        <div className="flex flex-col gap-2 py-1.5" aria-hidden="true">
          <Skeleton className="h-8 w-full rounded" />
          <Skeleton className="h-8 w-full rounded" />
        </div>
      )}
    </RailSection>
  );
}

/**
 * The fixed block that opens the dashboard: one queue of what is broken and
 * what waits for a decision, each row leading to the list it counts, beside
 * what is running and how much of each library its last scan identified.
 * Like the plugin strip it is an alert surface, so it sits above the grid a
 * user arranges and cannot be hidden with it.
 */
export function OperationsCenter(props: OperationsCenterProps) {
  const t = useTranslate();
  return (
    <section
      aria-label={t("dashboard.commandDescription")}
      data-slot="operations-center"
      className="grid min-w-0 gap-x-5 gap-y-4 min-[1081px]:grid-cols-[minmax(0,1fr)_minmax(260px,320px)]"
    >
      <Queue {...props} />
      <div className="flex min-w-0 flex-col gap-4 px-1 min-[1081px]:px-0 min-[1081px]:pt-2">
        <Running {...props} />
        <Coverage {...props} />
      </div>
    </section>
  );
}
