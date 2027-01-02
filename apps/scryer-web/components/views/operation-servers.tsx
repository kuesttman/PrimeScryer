import { Check, TriangleAlert, WifiOff } from "lucide-react";
import { Panel } from "@/components/common/panel";
import { Badge } from "@/components/ui/badge";
import { Progress } from "@/components/ui/progress";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { formatUiDateTime } from "@/lib/utils/date-format";
import {
  decimalSize,
  diskUsage,
  GB,
  type ExternalServer,
  type ServerData,
} from "@/lib/utils/operation-servers";

function Metric({
  label,
  text,
  value,
  warning,
}: {
  label: string;
  text: string;
  value: number;
  warning?: boolean;
}) {
  return (
    <div className="min-w-0 space-y-1.5">
      <div className="flex flex-wrap items-baseline justify-between gap-x-2">
        <span className="text-muted-foreground">{label}</span>
        <span className="font-medium">{text}</span>
      </div>
      <Progress
        className="h-1.5"
        value={value}
        indicatorClassName={
          warning ? "bg-[var(--scry-warning)]" : "bg-[var(--scry-info)]"
        }
        aria-label={label}
        aria-valuetext={text}
      />
    </div>
  );
}

export function ServerList({ servers }: { servers: ExternalServer[] }) {
  const t = useTranslate();
  const dateFormat = useUiDateTimeFormat();
  return (
    <Panel flush title={t("operations.servers")}>
      {servers.length === 0 ? (
        <p role="status" className="p-5 text-sm">
          {t("operations.noServers")}
        </p>
      ) : (
        <ul className="divide-y text-[13px]">
          {servers.map((s) => {
            const disk = diskUsage(s);
            return (
              <li
                key={s.id}
                className="grid gap-x-8 gap-y-3 p-4 lg:grid-cols-[minmax(0,19.5rem)_minmax(0,1fr)] lg:items-center"
              >
                <div className="min-w-0 space-y-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="text-[15px] font-semibold">{s.name}</h3>
                    {s.noSignal ? (
                      <Badge tone="negative">
                        <WifiOff />
                        {t("operations.noSignal")}
                      </Badge>
                    ) : (
                      <Badge tone="positive">
                        <Check />
                        {t("lists.accounts.connected")}
                      </Badge>
                    )}
                    {disk.warning && (
                      <Badge
                        tone="warning"
                        className="max-w-full whitespace-normal"
                      >
                        <TriangleAlert />
                        {t("operations.lowDisk")}
                      </Badge>
                    )}
                  </div>
                  <time
                    className="block text-muted-foreground"
                    dateTime={s.lastReportAt}
                  >
                    {t("operations.lastSignal", {
                      value: formatUiDateTime(s.lastReportAt, dateFormat, {
                        fallback: s.lastReportAt,
                      }),
                    })}
                  </time>
                  <div className="flex flex-wrap gap-1.5">
                    {s.activeRuns.map((run) => (
                      <Badge
                        key={run.id}
                        className="max-w-full whitespace-normal"
                      >
                        {run.displayName}
                      </Badge>
                    ))}
                    {!s.activeRuns.length && (
                      <span className="text-muted-foreground">
                        {t("operations.idle")}
                      </span>
                    )}
                  </div>
                </div>
                <div className="grid grid-cols-2 items-end gap-x-5 gap-y-3 tabular-nums sm:grid-cols-[minmax(0,1.7fr)_1fr_1fr_1fr]">
                  <div className="col-span-2 sm:col-span-1">
                    <Metric
                      label={t("operations.disk")}
                      text={`${t("dashboard.storageFree", { size: decimalSize(s.diskFreeBytes) })} / ${decimalSize(s.diskTotalBytes)}`}
                      value={disk.percent}
                      warning={disk.warning}
                    />
                  </div>
                  <Metric
                    label={t("transcoding.workers.cpu")}
                    text={`${Math.round(s.cpuPercent)}%`}
                    value={s.cpuPercent}
                  />
                  <Metric
                    label={t("transcoding.workers.memory")}
                    text={`${Math.round(s.memoryPercent)}%`}
                    value={s.memoryPercent}
                  />
                  <div className="col-span-2 flex justify-between sm:col-span-1 sm:block">
                    <div className="text-muted-foreground">
                      {t("settings.networkGroupTitle")}
                    </div>
                    <div className="font-medium">
                      {s.bandwidthMbps.toLocaleString()} Mbps
                    </div>
                  </div>
                </div>
              </li>
            );
          })}
        </ul>
      )}
    </Panel>
  );
}

export function DriveUsage({
  usage,
  quota,
}: {
  usage: ServerData["externalDriveUsage"];
  quota: number | null;
}) {
  const t = useTranslate();
  const total = Number(usage.totalBytes);
  const cap = quota ? quota * GB : 0;
  const scale = Math.max(cap, total, 1);
  const opacity = (index: number) => [1, 0.66, 0.4][index % 3];
  return (
    <div className="space-y-2 tabular-nums">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <span>
          <strong className="text-xl font-semibold">
            {decimalSize(total)}
          </strong>{" "}
          {cap ? `/ ${decimalSize(cap)}` : null} · {t("calendar.today")}
        </span>
        {cap > 0 && total >= cap && (
          <Badge tone="warning">
            <TriangleAlert />
            {t("operations.quotaReached")}
          </Badge>
        )}
      </div>
      <div
        aria-hidden
        className="flex h-2.5 overflow-hidden rounded-full bg-muted"
      >
        {usage.byKind.map(({ kind, bytes }, i) => (
          <span
            key={kind}
            className="bg-primary"
            style={{
              width: `${(Number(bytes) / scale) * 100}%`,
              opacity: opacity(i),
            }}
          />
        ))}
      </div>
      <ul className="flex flex-wrap gap-x-5 gap-y-1 text-[13px]">
        {usage.byKind.map(({ kind, bytes }, i) => (
          <li
            key={kind}
            className="flex max-w-full flex-wrap items-center gap-2"
          >
            <span
              aria-hidden
              className="size-2.5 shrink-0 rounded-sm bg-primary"
              style={{ opacity: opacity(i) }}
            />
            {kind}{" "}
            <span className="text-muted-foreground">{decimalSize(bytes)}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}
