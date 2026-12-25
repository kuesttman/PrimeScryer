/**
 * Pure model behind the dashboard's operations block: what is broken, what
 * waits for a decision, what is running, and how much of each library its
 * last scan identified.
 *
 * Every number here is one the server counted. The model only sorts, groups
 * and caps; the one derived figure, the identified share, is a ratio of two
 * server counts and says so where it is shown. A part that could not be read
 * is passed as null and contributes nothing, so one failed read never blanks
 * the others.
 */
import type { Facet } from "../types/titles.ts";

/** One more than the block shows, so a full page is known to be a floor. */
export const OPS_FAILED_JOBS_LIMIT = 21;
/** How many catalog sources the block reads and compares. */
export const OPS_CATALOG_SOURCES_LIMIT = 8;
/** Active runs listed before the rest collapse into a count. */
export const OPS_RUNNING_VISIBLE = 4;
/** Names a queue row spells out before it stops. */
export const OPS_SUBJECTS_VISIBLE = 3;
/** A scan with no progress update for this long is called stalled. */
export const OPS_STALL_AFTER_MS = 10 * 60_000;

export type OpsFacetCounts = { movie: number; series: number; anime: number };

export type OpsActiveRun = {
  id: string;
  jobKey: string;
  displayName: string;
  status: string;
  startedAt: string;
  longRunning: boolean;
  progress: { done: number | null; total: number | null } | null;
  libraryScanProgress: { updatedAt: string } | null;
};

export type OpsFailedRun = {
  id: string;
  jobKey: string;
  displayName: string;
  completedAt: string | null;
};

export type OpsLatestRun = {
  jobKey: string;
  status: string;
  startedAt: string;
  completedAt: string | null;
  summaryJson: unknown;
};

export type OpsJobsData = {
  services: { key: string; state: string }[];
  activeJobRuns: OpsActiveRun[];
  failedJobRuns: OpsFailedRun[];
  latestJobRuns: OpsLatestRun[];
};

export type OpsStorageRoot = {
  path: string;
  facet: Facet;
  /** Null when the filesystem behind the root could not be inspected. */
  totalBytes: number | null;
};

export type OpsCatalogSource = {
  id: string;
  name: string;
  lastSyncAt: string | null;
  lastSyncOutcome: "ACTIVATED" | "FAILED" | null;
  /** Null when the source has no active list to compare. */
  comparison: {
    status: string;
    /** Only present once a comparison round has completed. */
    counts: { uncertain: number; total: number } | null;
  } | null;
};

export type OpsCatalogData = {
  sources: OpsCatalogSource[];
  /** More sources exist than the block read. */
  capped: boolean;
};

export type OpsAttentionData = {
  pendingImports: OpsFacetCounts;
  pendingRequests: number;
  manualImports: number;
};

export type OpsInput = {
  attention: OpsAttentionData | null;
  jobs: OpsJobsData | null;
  storage: OpsStorageRoot[] | null;
  catalog: OpsCatalogData | null;
  isFacetVisible: (facet: Facet) => boolean;
};

export type OpsQueueKind =
  | "servicesFailing"
  | "rootsUnreachable"
  | "sourcesFailing"
  | "scansFailed"
  | "jobsFailed"
  | "jobsPaused"
  | "manualImports"
  | "requests"
  | "pendingImports"
  | "uncertainOffers";

export type OpsSeverity = "broken" | "waiting";

/** What a row is about, as data; the view turns each into words. */
export type OpsSubject =
  | { type: "service"; key: string }
  | { type: "path"; path: string }
  | { type: "source"; name: string }
  | { type: "facet"; facet: Facet }
  | { type: "job"; jobKey: string; displayName: string };

export type OpsQueueItem = {
  id: string;
  kind: OpsQueueKind;
  severity: OpsSeverity;
  count: number;
  /** The count is a floor: the read stopped at its limit. */
  capped: boolean;
  /** The library a row is for or opens, when it has one. */
  facet: Facet | null;
  subjects: OpsSubject[];
  /** How many more subjects there are than `subjects` names. */
  moreSubjects: number;
  /** Offers compared, for an uncertain-offers row. */
  total: number | null;
  /** When the condition started or last happened, for an age. */
  since: string | null;
};

const FACET_COUNT_KEYS: readonly [Facet, keyof OpsFacetCounts][] = [
  ["MOVIE", "movie"],
  ["SERIES", "series"],
  ["ANIME", "anime"],
];

const SCAN_JOB_FACET: Readonly<Record<string, Facet>> = {
  LIBRARY_SCAN_MOVIES: "MOVIE",
  BACKGROUND_LIBRARY_REFRESH_MOVIES: "MOVIE",
  LIBRARY_SCAN_SERIES: "SERIES",
  BACKGROUND_LIBRARY_REFRESH_SERIES: "SERIES",
  LIBRARY_SCAN_ANIME: "ANIME",
  BACKGROUND_LIBRARY_REFRESH_ANIME: "ANIME",
};

const RUNNING_STATUSES = new Set(["DISCOVERING", "RUNNING", "CANCELLING"]);
const FINISHED_SCAN_STATUSES = new Set(["COMPLETED", "WARNING"]);

function item(
  kind: OpsQueueKind,
  severity: OpsSeverity,
  count: number,
  patch: Partial<OpsQueueItem> = {},
): OpsQueueItem {
  return {
    id: kind,
    kind,
    severity,
    count,
    capped: false,
    facet: null,
    subjects: [],
    moreSubjects: 0,
    total: null,
    since: null,
    ...patch,
  };
}

function withSubjects(subjects: OpsSubject[]) {
  return {
    subjects: subjects.slice(0, OPS_SUBJECTS_VISIBLE),
    moreSubjects: Math.max(0, subjects.length - OPS_SUBJECTS_VISIBLE),
  };
}

function timeOf(value: string | null | undefined): number {
  const parsed = value ? Date.parse(value) : Number.NaN;
  return Number.isNaN(parsed) ? Number.NEGATIVE_INFINITY : parsed;
}

/** The most recently started scan run of each facet, of either scan job. */
function newestScanRunByFacet(runs: OpsLatestRun[]): Map<Facet, OpsLatestRun> {
  const newest = new Map<Facet, OpsLatestRun>();
  for (const run of runs) {
    const facet = SCAN_JOB_FACET[run.jobKey];
    if (!facet) continue;
    const current = newest.get(facet);
    if (!current || timeOf(run.startedAt) > timeOf(current.startedAt)) {
      newest.set(facet, run);
    }
  }
  return newest;
}

function catalogSourceFailing(source: OpsCatalogSource): boolean {
  return (
    source.lastSyncOutcome === "FAILED" ||
    source.comparison?.status === "FAILED"
  );
}

/**
 * The queue: broken things first, then what waits for a decision, in a fixed
 * order of urgency. Rows of a facet the viewer does not see are left out.
 */
export function buildOpsQueue(input: OpsInput): OpsQueueItem[] {
  const broken: OpsQueueItem[] = [];
  const waiting: OpsQueueItem[] = [];
  const { attention, jobs, storage, catalog, isFacetVisible } = input;

  if (jobs) {
    const failing = jobs.services.filter(
      (service) => service.state === "FAILING",
    );
    if (failing.length > 0) {
      broken.push(
        item("servicesFailing", "broken", failing.length, {
          ...withSubjects(
            failing.map((service) => ({ type: "service", key: service.key })),
          ),
        }),
      );
    }
  }

  if (storage) {
    const unreachable = storage.filter((root) => root.totalBytes === null);
    if (unreachable.length > 0) {
      // The row opens the library settings of the first root it names, when
      // that library is one the viewer is offered.
      const firstFacet = unreachable[0]?.facet ?? null;
      broken.push(
        item("rootsUnreachable", "broken", unreachable.length, {
          facet: firstFacet && isFacetVisible(firstFacet) ? firstFacet : null,
          ...withSubjects(
            unreachable.map((root) => ({ type: "path", path: root.path })),
          ),
        }),
      );
    }
  }

  if (catalog) {
    const failing = catalog.sources.filter(catalogSourceFailing);
    if (failing.length > 0) {
      broken.push(
        item("sourcesFailing", "broken", failing.length, {
          ...withSubjects(
            failing.map((source) => ({ type: "source", name: source.name })),
          ),
          since:
            failing
              .map((source) => source.lastSyncAt)
              .filter((value): value is string => value !== null)
              .sort((left, right) => timeOf(left) - timeOf(right))[0] ?? null,
        }),
      );
    }
  }

  if (jobs) {
    const failedScans = [...newestScanRunByFacet(jobs.latestJobRuns)].filter(
      ([facet, run]) => run.status === "FAILED" && isFacetVisible(facet),
    );
    if (failedScans.length > 0) {
      broken.push(
        item("scansFailed", "broken", failedScans.length, {
          ...withSubjects(
            FACET_COUNT_KEYS.filter(([facet]) =>
              failedScans.some(([failed]) => failed === facet),
            ).map(([facet]) => ({ type: "facet", facet })),
          ),
          since:
            failedScans
              .map(([, run]) => run.completedAt ?? run.startedAt)
              .sort((left, right) => timeOf(right) - timeOf(left))[0] ?? null,
        }),
      );
    }

    if (jobs.failedJobRuns.length > 0) {
      const capped = jobs.failedJobRuns.length >= OPS_FAILED_JOBS_LIMIT;
      const newest = [...jobs.failedJobRuns].sort(
        (left, right) => timeOf(right.completedAt) - timeOf(left.completedAt),
      )[0];
      broken.push(
        item(
          "jobsFailed",
          "broken",
          capped ? OPS_FAILED_JOBS_LIMIT - 1 : jobs.failedJobRuns.length,
          {
            capped,
            subjects: newest
              ? [
                  {
                    type: "job",
                    jobKey: newest.jobKey,
                    displayName: newest.displayName,
                  },
                ]
              : [],
            since: newest?.completedAt ?? null,
          },
        ),
      );
    }

    const paused = jobs.activeJobRuns.filter((run) => run.status === "PAUSED");
    if (paused.length > 0) {
      waiting.push(
        item("jobsPaused", "waiting", paused.length, {
          ...withSubjects(
            paused.map((run) => ({
              type: "job",
              jobKey: run.jobKey,
              displayName: run.displayName,
            })),
          ),
        }),
      );
    }
  }

  if (attention) {
    if (attention.manualImports > 0) {
      waiting.push(item("manualImports", "waiting", attention.manualImports));
    }
    if (attention.pendingRequests > 0) {
      waiting.push(item("requests", "waiting", attention.pendingRequests));
    }
    const pending = FACET_COUNT_KEYS.map(([facet, key]) => ({
      facet,
      count: attention.pendingImports[key],
    }))
      .filter(({ facet, count }) => count > 0 && isFacetVisible(facet))
      .sort((left, right) => right.count - left.count);
    for (const { facet, count } of pending) {
      waiting.push(
        item("pendingImports", "waiting", count, {
          id: `pendingImports:${facet}`,
          facet,
        }),
      );
    }
  }

  if (catalog) {
    const uncertain = catalog.sources
      .map((source) => ({ source, counts: source.comparison?.counts ?? null }))
      .filter(
        (
          entry,
        ): entry is {
          source: OpsCatalogSource;
          counts: { uncertain: number; total: number };
        } => entry.counts !== null && entry.counts.uncertain > 0,
      )
      .sort((left, right) => right.counts.uncertain - left.counts.uncertain);
    for (const { source, counts } of uncertain) {
      waiting.push(
        item("uncertainOffers", "waiting", counts.uncertain, {
          id: `uncertainOffers:${source.id}`,
          subjects: [{ type: "source", name: source.name }],
          total: counts.total,
        }),
      );
    }
  }

  return [...broken, ...waiting];
}

export type OpsRun = {
  id: string;
  jobKey: string;
  displayName: string;
  startedAt: string;
  /** Units done of a known total; null when the run reports no total. */
  progress: { done: number; total: number } | null;
  /** Last progress update of a scan that stopped moving, else null. */
  stalledSince: string | null;
};

export type OpsRunning = {
  runs: OpsRun[];
  moreRuns: number;
  /** Runs accepted and waiting their turn. */
  queued: number;
  services: { total: number; failing: number } | null;
  roots: { total: number; unreachable: number } | null;
};

function usableProgress(
  progress: OpsActiveRun["progress"],
): OpsRun["progress"] {
  if (
    !progress ||
    typeof progress.done !== "number" ||
    typeof progress.total !== "number" ||
    !Number.isFinite(progress.done) ||
    !Number.isFinite(progress.total) ||
    progress.total <= 0
  ) {
    return null;
  }
  return {
    done: Math.max(0, Math.min(progress.done, progress.total)),
    total: progress.total,
  };
}

/** What is running now, and whether the services and roots answer. */
export function buildOpsRunning(
  jobs: OpsJobsData | null,
  storage: OpsStorageRoot[] | null,
  nowMs: number,
): OpsRunning {
  const active = (jobs?.activeJobRuns ?? [])
    .filter((run) => RUNNING_STATUSES.has(run.status))
    // Work people wait for leads; the order within each group is the server's.
    .map((run, index) => ({ run, index }))
    .sort(
      (left, right) =>
        Number(right.run.longRunning) - Number(left.run.longRunning) ||
        left.index - right.index,
    )
    .map(({ run }) => run);

  const runs = active.slice(0, OPS_RUNNING_VISIBLE).map((run): OpsRun => {
    const updatedAt = run.libraryScanProgress?.updatedAt ?? null;
    const stalled =
      updatedAt !== null &&
      Number.isFinite(timeOf(updatedAt)) &&
      nowMs - timeOf(updatedAt) > OPS_STALL_AFTER_MS;
    return {
      id: run.id,
      jobKey: run.jobKey,
      displayName: run.displayName,
      startedAt: run.startedAt,
      progress: usableProgress(run.progress),
      stalledSince: stalled ? updatedAt : null,
    };
  });

  return {
    runs,
    moreRuns: Math.max(0, active.length - runs.length),
    queued: (jobs?.activeJobRuns ?? []).filter((run) => run.status === "QUEUED")
      .length,
    services: jobs
      ? {
          total: jobs.services.length,
          failing: jobs.services.filter(
            (service) => service.state === "FAILING",
          ).length,
        }
      : null,
    roots: storage
      ? {
          total: storage.length,
          unreachable: storage.filter((root) => root.totalBytes === null)
            .length,
        }
      : null,
  };
}

export type OpsScanCounts = {
  /** Items the scan read. */
  scanned: number;
  /** Items the scan left unmatched. */
  unmatched: number;
};

export type OpsCoverage = {
  facet: Facet;
  /** The newest finished scan of the facet, or null when there is none. */
  scan: (OpsScanCounts & { completedAt: string | null }) | null;
};

function scanCounts(summary: unknown): OpsScanCounts | null {
  if (typeof summary !== "object" || summary === null) return null;
  const { scanned, unmatched } = summary as Record<string, unknown>;
  if (
    typeof scanned !== "number" ||
    typeof unmatched !== "number" ||
    !Number.isFinite(scanned) ||
    !Number.isFinite(unmatched) ||
    scanned < 0 ||
    unmatched < 0
  ) {
    return null;
  }
  return { scanned, unmatched };
}

/**
 * What the newest finished scan of each visible facet read and left
 * unmatched. The counts are the scan's own summary, not a recount.
 */
export function buildOpsCoverage(
  jobs: OpsJobsData | null,
  visibleFacets: readonly Facet[],
): OpsCoverage[] {
  if (!jobs) return [];
  const newest = new Map<Facet, NonNullable<OpsCoverage["scan"]>>();
  for (const run of jobs.latestJobRuns) {
    const facet = SCAN_JOB_FACET[run.jobKey];
    if (!facet || !FINISHED_SCAN_STATUSES.has(run.status)) continue;
    const counts = scanCounts(run.summaryJson);
    if (!counts) continue;
    const current = newest.get(facet);
    if (!current || timeOf(run.completedAt) > timeOf(current.completedAt)) {
      newest.set(facet, { ...counts, completedAt: run.completedAt });
    }
  }
  return visibleFacets.map((facet) => ({
    facet,
    scan: newest.get(facet) ?? null,
  }));
}

/**
 * Share of the scanned items the scan did not leave unmatched, in percent with
 * one decimal. It rounds down, so anything left unmatched keeps it below 100.
 * Null when the scan read nothing.
 */
export function opsIdentifiedPercent(counts: OpsScanCounts): number | null {
  if (counts.scanned <= 0) return null;
  const identified = Math.max(0, counts.scanned - counts.unmatched);
  return Math.floor((identified / counts.scanned) * 1000) / 10;
}

export type OpsAttentionArea = "system" | "jobs" | "catalogSources" | "imports";

const KIND_AREA: Readonly<Record<OpsQueueKind, OpsAttentionArea | null>> = {
  servicesFailing: "system",
  rootsUnreachable: "system",
  sourcesFailing: "catalogSources",
  scansFailed: "jobs",
  jobsFailed: "jobs",
  jobsPaused: "jobs",
  // The dashboard header already counts these two on its own.
  manualImports: null,
  requests: null,
  pendingImports: "imports",
  uncertainOffers: "catalogSources",
};

/** What the queue adds to the header's attention count, and from where. */
export function opsAttention(queue: readonly OpsQueueItem[]): {
  count: number;
  areas: OpsAttentionArea[];
} {
  let count = 0;
  const areas: OpsAttentionArea[] = [];
  for (const entry of queue) {
    const area = KIND_AREA[entry.kind];
    if (!area) continue;
    count += entry.count;
    if (!areas.includes(area)) areas.push(area);
  }
  return { count, areas };
}
