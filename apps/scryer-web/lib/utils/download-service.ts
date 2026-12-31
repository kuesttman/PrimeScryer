import type { Translate } from "@/components/root/types";

export type Connection = {
  name: string;
  baseUrl: string;
  enabled: boolean;
  hasKey: boolean;
  checkedAt: string | null;
  resultCode: string | null;
};
export type Health = {
  state: string;
  checkedAt: string;
  checks: Checks;
};
export type Checks = {
  service: Status;
  session: Session;
  drive: Drive;
  disk: Disk;
  inventory: Inventory;
};
export type Status = {
  state: string;
  code: string;
  batch: string;
  quietSeconds: number | null;
  failedTitles: number;
};
export type Session = {
  state: string;
  code: string;
};
export type Drive = {
  state: string;
  code: string;
  failedTitles: number;
  lastUploadAt: string | null;
};
export type Disk = {
  state: string;
  code: string;
  freeBytes: number;
  limitBytes: number;
};
export type Inventory = {
  state: string;
  code: string;
  files: number | null;
};
export type Scans = {
  full: FullScan;
  daily: DailyScan;
  reopen: ReopenScan;
};
export type FullScan = {
  state: string;
  done: number | null;
  total: number | null;
  totalIsEstimate: boolean;
  unit: string;
  startedAt: string | null;
  finishedAt: string | null;
  nextAt: string | null;
  lastProgressAt: string | null;
};
export type DailyScan = {
  state: string;
  done: number | null;
  total: number | null;
  totalIsEstimate: boolean;
  unit: string;
  startedAt: string | null;
  finishedAt: string | null;
  nextAt: string | null;
  titles: Count[];
};
export type Count = {
  status: string;
  count: number;
};
export type ReopenScan = {
  state: string;
  done: number | null;
  total: number | null;
  totalIsEstimate: boolean;
  unit: string;
  startedAt: string | null;
  finishedAt: string | null;
  nextAt: string | null;
};
export type Downloads = {
  inProgress: Transfer[];
  queue: Queue;
};
export type Transfer = {
  path: string;
  stage: string;
  bytesDone: number;
  bytesTotal: number | null;
  bytesPerSecond: number | null;
};
export type Queue = {
  items: QueuedTitle[];
  total: number;
  next: string | null;
};
export type QueuedTitle = {
  source: string;
  status: string;
  since: string | null;
};
export type Logs = {
  items: LogEntry[];
  next: string;
};
export type LogEntry = {
  at: string;
  level: string;
  source: string;
  message: string;
};

export type Area = "health" | "scans" | "downloads" | "logs";

export const interval = (area: Area) => (area === "downloads" ? 5000 : 60000);

export function watchArea(
  tab: EventTarget & { hidden: boolean },
  area: Area,
  refresh: () => void,
) {
  let timer: ReturnType<typeof setInterval> | undefined;
  const resume = () => {
    clearInterval(timer);
    if (tab.hidden) return;
    refresh();
    timer = setInterval(refresh, interval(area));
  };
  tab.addEventListener("visibilitychange", resume);
  resume();
  return () => {
    clearInterval(timer);
    tab.removeEventListener("visibilitychange", resume);
  };
}

export function appendLogs(previous: Logs | null, page: Logs): Logs {
  return {
    next: page.next,
    items: [...(previous?.items ?? []), ...page.items].slice(-500),
  };
}

export type Snapshot = {
  connection?: Connection | null;
  health?: Health;
  scans?: Scans;
  downloads?: Downloads;
  downloadCursor?: string | null;
  failedPage?: { cursor: string | null; revision: number };
  logs?: Logs;
  error?: string;
  moreLogs?: boolean;
};

export function queuePage(
  snapshot: Snapshot,
  cursor: string | null,
  revision: number,
) {
  const failed =
    snapshot.failedPage?.cursor === cursor &&
    snapshot.failedPage.revision === revision;
  return {
    paged: snapshot.downloadCursor != null,
    busy:
      snapshot.downloads !== undefined &&
      snapshot.downloadCursor !== cursor &&
      !failed,
  };
}

export function serviceLoading(snapshot: Snapshot) {
  const { connection, error, health, scans, downloads, logs } = snapshot;
  return (
    (connection === undefined || connection?.enabled === true) &&
    !error &&
    !health &&
    !scans &&
    !downloads &&
    !logs
  );
}

// A new cursor replaces the watcher, not the visible page. Only the current
// watcher may publish, even if the previous poll finishes after navigation.
export function watchSnapshots(
  tab: EventTarget & { hidden: boolean },
  area: Area,
  read: (active: () => boolean) => Promise<Snapshot | undefined>,
  publish: (snapshot: Snapshot) => void,
) {
  let active = true;
  let busy = false;
  const stop = watchArea(tab, area, async () => {
    if (busy || !active || tab.hidden) return;
    busy = true;
    let next: Snapshot | undefined;
    try {
      next = await read(() => active);
    } catch {
      next = { error: "DOWNLOAD_SERVICE_UNREACHABLE" };
    } finally {
      busy = false;
    }
    if (active && next) publish(next);
  });
  return () => {
    active = false;
    stop();
  };
}

// Detach this ref before disabling a control, while it still owns focus.
export function restoreServiceFocus(node: HTMLElement | null) {
  if (!node) return;
  return () => {
    if (node.contains(node.ownerDocument.activeElement))
      node
        .closest<HTMLElement>("[data-service-focus]")
        ?.focus({ preventScroll: true });
  };
}

export function restoreRemovalFocus(event: Event, target: HTMLElement | null) {
  if (!target) return;
  event.preventDefault();
  const doc = target.ownerDocument;
  if (doc.activeElement === doc.body) target.focus({ preventScroll: true });
}

export const permissionDenied = "AUTHORIZATION_ACTION_PERMISSION_DENIED";

function clearsData(error: string) {
  return (
    error === "DOWNLOAD_SERVICE_MISSING" ||
    error === "DOWNLOAD_SERVICE_DISABLED" ||
    error === permissionDenied
  );
}

// The parent keys the area by tab and level. Only retain
// data within that same view, and never across a change of service address.
export function mergeSnapshot(previous: Snapshot, next: Snapshot): Snapshot {
  // Log refreshes already carry the retained tail or an explicit reset.
  if (!next.error || clearsData(next.error) || "logs" in next) return next;
  if (
    next.connection &&
    next.connection.baseUrl !== previous.connection?.baseUrl
  )
    return next;
  return { ...previous, ...next };
}

export async function refreshLogs(
  logs: Logs | undefined,
  read: (after: string | null, limit: number) => Promise<Logs | string>,
  canRead: () => boolean = () => true,
): Promise<Pick<Snapshot, "logs" | "error" | "moreLogs">> {
  const limit = 100;
  let restarted = false;
  let pages = 0;
  while (pages < 10 && canRead()) {
    let page: Logs | string;
    try {
      page = await read(logs?.next ?? null, limit);
    } catch {
      return { logs, error: "DOWNLOAD_SERVICE_UNREACHABLE" };
    }
    if (page === "CURSOR_INVALID") {
      logs = undefined;
      if (!restarted) {
        restarted = true;
        continue;
      }
    }
    if (typeof page === "string")
      return { logs: clearsData(page) ? undefined : logs, error: page };
    logs = appendLogs(logs ?? null, page);
    if (page.items.length < limit) return { logs, moreLogs: false };
    pages++;
  }
  return { logs, moreLogs: pages === 10 };
}

export function progress(done: number | null, total: number | null) {
  return total === null || total <= 0 || done === null
    ? null
    : Math.min(100, Math.round((100 * done) / total));
}

export function displayValue<T>(
  value: T | null,
  format: (value: T) => string,
  missing: string,
) {
  return value === null ? missing : format(value);
}

export const codeKeys: Record<string, string> = {
  SERVICE_OK: "acquisitionSources.testReachable",
  SERVICE_PENDING: "downloadService.failed",
  SERVICE_RETRYING: "downloadService.retrying",
  SERVICE_STALLED: "downloadService.stalled",
  SERVICE_SILENT: "downloadService.silent",
  SERVICE_STOPPED: "downloadService.stopped",
  SERVICE_UNKNOWN: "label.unknown",
  SESSION_OK: "dashboard.statusOk",
  SESSION_REFUSED: "downloadService.login",
  DRIVE_OK: "dashboard.statusOk",
  DRIVE_FAILURES: "downloadService.uploads",
  DISK_OK: "dashboard.statusOk",
  DISK_LOW: "importHistory.skipReason.DISK_FULL",
  INVENTORY_OK: "dashboard.statusOk",
  INVENTORY_MISSING: "episode.missing",
  INVENTORY_UNREADABLE: "downloadService.unreadable",
  INVENTORY_SHRUNK: "downloadService.shrunk",
  AUTH_REQUIRED: "acquisitionSources.testCredentialRejected",
  CURSOR_INVALID: "downloadService.cursor",
  PARAM_INVALID: "downloadService.invalid",
  INTERNAL_ERROR: "error.internal",
  STATE_UNAVAILABLE: "search.unavailable",
  DOWNLOAD_SERVICE_SETTINGS: "downloadService.invalid",
  DOWNLOAD_SERVICE_KEY: "downloadService.keyNeeded",
  DOWNLOAD_SERVICE_VAULT: "error.reason.SECURITY_CREDENTIALS_UNAVAILABLE",
  DOWNLOAD_SERVICE_CONFLICT: "rename.tag.collision",
  DOWNLOAD_SERVICE_MISSING: "downloadService.configure",
  MFA_STEP_UP_REQUIRED: "error.mfaStepUpRequired",
  DOWNLOAD_SERVICE_DISABLED: "label.disabled",
  DOWNLOAD_SERVICE_PARAMETERS: "downloadService.invalid",
  DOWNLOAD_SERVICE_TIMEOUT: "settings.proxyTimeout",
  DOWNLOAD_SERVICE_UNREACHABLE: "error.fallback.connectionFailed",
  DOWNLOAD_SERVICE_REDIRECT: "downloadService.redirect",
  DOWNLOAD_SERVICE_TOO_LARGE: "downloadService.large",
  DOWNLOAD_SERVICE_CONTRACT: "acquisitionSources.testInvalidResponse",
  DOWNLOAD_SERVICE_REMOTE: "scoring.rejected",
  DOWNLOAD_SERVICE_BUSY: "indexerClients.outcome.unavailable",
  [permissionDenied]: "status.permissionDenied",
  ok: "dashboard.statusOk",
  attention: "jobs.status.warning",
  down: "search.unavailable",
  unknown: "label.unknown",
  starting: "downloadService.starting",
  running: "jobs.status.running",
  finished: "jobs.status.completed",
  pending: "requests.status.pending",
  failed: "jobs.status.failed",
  stopped: "downloadService.stopped",
  never: "jobs.never",
  waiting: "wanted.tabWaiting",
  rate_limited: "downloadService.limited",
  folders: "deletePreview.folders",
  titles: "missingInventory.titles",
  downloading: "queue.state.downloading",
  uploading: "downloadService.uploading",
  paused: "queue.state.paused",
  reopened: "downloadService.reopened",
  partial: "title.catalogFilters.presencePartial",
  upload_failed: "downloadService.uploads",
  no_space: "importHistory.skipReason.DISK_FULL",
  error: "dashboard.statusError",
  warning: "jobs.status.warning",
  info: "mediaFile.allInfo",
};

export function codeText(t: Translate, code: string) {
  return Object.hasOwn(codeKeys, code)
    ? t(codeKeys[code])
    : `${t("label.unknown")} (${code})`;
}
