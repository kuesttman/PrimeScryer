type Bytes = number | string;
type Traffic = { bandwidthMbps: number; noSignal: boolean };
export type ExternalServer = Traffic & {
  id: string;
  name: string;
  diskFreeBytes: Bytes;
  diskTotalBytes: Bytes;
  cpuPercent: number;
  memoryPercent: number;
  lastReportAt: string;
  activeRuns: {
    id: string;
    displayName: string;
    externalWork: { kind: string } | null;
  }[];
};
export type ServerData = {
  externalServers: ExternalServer[];
  externalDriveUsage: {
    totalBytes: Bytes;
    byKind: { kind: string; bytes: Bytes }[];
  };
};
export const WEEK = [
  "MONDAY",
  "TUESDAY",
  "WEDNESDAY",
  "THURSDAY",
  "FRIDAY",
  "SATURDAY",
  "SUNDAY",
] as const;
export type PauseWindow = {
  enabled: boolean;
  name: string;
  days: (typeof WEEK)[number][];
  from: string;
  until: string;
  kind: string | null;
};
export type Limits = {
  driveQuotaGb: number | null;
  quotaAction: "PAUSE" | "WARN";
  bandwidth: { serverId: string; mbps: number }[];
  pauses: PauseWindow[];
};
export type Summary = {
  externalServers: Traffic[];
  operationsLimits: {
    driveQuotaGb: number | null;
    bandwidth: { mbps: number }[];
    pauses: { enabled: boolean }[];
  };
  externalDriveUsage: { totalBytes: Bytes };
};

// A failed refresh must not take away what is on screen.
export function latestGood<T>(
  previous: T | undefined,
  { data, error }: { data?: T; error?: unknown },
) {
  return data && !error ? data : previous;
}

// Failures do not stop the refresh; only a refusal or a hidden tab does.
export function pollServers({
  visible,
  fetching,
  denied,
}: Record<"visible" | "fetching" | "denied", boolean>) {
  return visible && !fetching && !denied;
}

export const GB = 1_000_000_000;
export function decimalSize(bytes: Bytes, locale?: string) {
  let size = Number(bytes);
  const units = ["B", "kB", "MB", "GB", "TB", "PB", "EB"];
  let index = 0;
  while (size >= 1000 && index < units.length - 1) {
    size /= 1000;
    index++;
  }
  return `${size.toLocaleString(locale, { maximumFractionDigits: 2 })} ${units[index]}`;
}

export function diskUsage(
  server: Pick<ExternalServer, "diskFreeBytes" | "diskTotalBytes">,
) {
  const free = Number(server.diskFreeBytes);
  const total = Number(server.diskTotalBytes);
  return { percent: 100 * (1 - free / total), warning: free <= total / 10 };
}

export function operationSummary({
  externalServers,
  operationsLimits,
  externalDriveUsage,
}: Summary) {
  const { driveQuotaGb, bandwidth, pauses } = operationsLimits;
  if (
    !externalServers.length &&
    !driveQuotaGb &&
    !bandwidth.length &&
    !pauses.some((p) => p.enabled)
  )
    return null;
  const online = externalServers.filter((server) => !server.noSignal);
  return {
    mbps: online.length
      ? online.reduce((sum, server) => sum + server.bandwidthMbps, 0)
      : null,
    used: externalDriveUsage.totalBytes,
    quota: driveQuotaGb,
  };
}

// Keep caps for servers that have not reported yet. A save replaces every limit.
export function bandwidthServers(
  servers: ExternalServer[],
  caps: Limits["bandwidth"],
) {
  const names = new Map(servers.map((s) => [s.id, s.name]));
  for (const { serverId } of caps)
    if (!names.has(serverId)) names.set(serverId, serverId);
  return Array.from(names);
}

export function limitsDraft(limits: Limits) {
  return {
    quota: limits.driveQuotaGb?.toString() ?? "",
    action: limits.quotaAction,
    caps: new Map(limits.bandwidth.map((b) => [b.serverId, String(b.mbps)])),
    // Pick input fields explicitly. Responses may include __typename.
    pauses: limits.pauses.map(({ name, days, from, until, enabled, kind }) => ({
      name,
      days,
      from,
      until,
      enabled,
      kind,
    })),
  };
}
export type LimitsDraft = ReturnType<typeof limitsDraft>;

export function validCap(value: string) {
  return (
    value === "" ||
    (/^\d+$/.test(value) && Number(value) > 0 && Number(value) <= 2147483647)
  );
}
export function pauseErrors(p: PauseWindow) {
  const time = /^([01]\d|2[0-3]):[0-5]\d$/;
  return {
    name:
      !p.name.trim() ||
      Array.from(p.name).length > 80 ||
      /\p{Cc}|:\/\/[^/?#]*@/u.test(p.name),
    days: !p.days.length,
    from: !time.test(p.from),
    until: !time.test(p.until) || p.from === p.until,
    kind:
      p.kind !== null &&
      (p.kind.length > 40 || !/^[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)*$/.test(p.kind)),
  };
}
export function limitsInput(draft: LimitsDraft): Limits | null {
  const bandwidth = [];
  for (const [serverId, value] of draft.caps) {
    if (!validCap(value)) return null;
    if (value) bandwidth.push({ serverId, mbps: Number(value) });
  }
  if (
    !validCap(draft.quota) ||
    bandwidth.length > 64 ||
    draft.pauses.length > 64 ||
    draft.pauses.some((p) => Object.values(pauseErrors(p)).some(Boolean))
  )
    return null;
  return {
    driveQuotaGb: draft.quota ? Number(draft.quota) : null,
    quotaAction: draft.action,
    bandwidth,
    pauses: draft.pauses,
  };
}

export function pauseSegments({ from, until }: PauseWindow) {
  const minutes = (value: string) =>
    Number(value.slice(0, 2)) * 60 + Number(value.slice(3));
  const start = minutes(from);
  const end = minutes(until);
  if (!Number.isFinite(start + end) || start === end) return [];
  return start < end
    ? [[start, end]]
    : [
        [start, 1440],
        [0, end],
      ];
}
