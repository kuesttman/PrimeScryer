import { useRef, useState } from "react";
import { Panel } from "@/components/common/panel";
import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Progress } from "@/components/ui/progress";
import { Switch } from "@/components/ui/switch";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { scaleByteCount } from "@/lib/utils/byte-size";
import { documentUiLanguage } from "@/lib/utils/cron-description";
import { formatUiDateTime } from "@/lib/utils/date-format";
import {
  type Connection,
  type Health,
  type Scans,
  type Downloads,
  type Logs,
  codeText,
  displayValue,
  progress,
  permissionDenied,
  restoreServiceFocus,
  restoreRemovalFocus,
} from "@/lib/utils/download-service";

const rowClass =
  "space-y-2 border-t border-[var(--scry-border3)] px-4 py-3 first:border-t-0";
const muted = "text-xs tabular-nums text-[var(--scry-muted3)]";

function quietTime(seconds: number, locale: string | undefined) {
  const units = [
    ["hour", Math.floor(seconds / 3600)],
    ["minute", Math.floor((seconds % 3600) / 60)],
    ["second", seconds % 60],
  ] as const;
  return units
    .filter(([unit, value]) => value || (seconds === 0 && unit === "second"))
    .map(([unit, value]) =>
      new Intl.NumberFormat(locale, { style: "unit", unit }).format(value),
    )
    .join(" ");
}

function useLabels() {
  const t = useTranslate();
  const missing = t("downloadService.unknown");
  const dateTimeFormat = useUiDateTimeFormat();
  const locale = documentUiLanguage() ?? undefined;
  const number = new Intl.NumberFormat(locale).format;
  return {
    t,
    missing,
    code: (value: string) => codeText(t, value),
    date: (value: string | null) =>
      formatUiDateTime(value, dateTimeFormat, { fallback: missing }),
    count: (value: number | null) => displayValue(value, number, missing),
    duration: (seconds: number | null) =>
      seconds === null ? null : quietTime(seconds, locale),
    size: (bytes: number | null) => {
      const scaled = bytes === null ? null : scaleByteCount(bytes);
      if (!scaled) return missing;
      const value = Number(scaled.value).toLocaleString(locale, {
        minimumFractionDigits: scaled.value.includes(".") ? 1 : 0,
      });
      return value + " " + scaled.unit;
    },
  };
}

function Status({ state, text }: { state: string; text: string }) {
  const tone = ["ok", "finished"].includes(state)
    ? "positive"
    : ["failed", "error", "down"].includes(state)
      ? "negative"
      : ["attention", "warning", "rate_limited", "pending"].includes(state)
        ? "warning"
        : ["running", "downloading", "uploading"].includes(state)
          ? "info"
          : "neutral";
  return (
    <Badge
      tone={tone}
      className="max-w-full whitespace-normal [overflow-wrap:anywhere]"
    >
      {text}
    </Badge>
  );
}

export function ServiceError({
  error,
  paged,
  retry,
  go,
}: {
  error: string;
  paged: boolean;
  retry: () => void;
  go: (after: string | null) => void;
}) {
  const t = useTranslate();
  return (
    <div
      role="alert"
      className="flex flex-wrap items-center gap-2 text-[var(--scry-danger-text)]"
    >
      {codeText(t, error)}
      {error !== permissionDenied ? (
        <>
          <Button
            ref={restoreServiceFocus}
            size="sm"
            variant="outline"
            onClick={retry}
          >
            {t("label.retry")}
          </Button>
          {paged ? (
            <Button
              ref={restoreServiceFocus}
              size="sm"
              variant="outline"
              onClick={() => go(null)}
            >
              {t("label.refresh")}
            </Button>
          ) : null}
        </>
      ) : null}
    </div>
  );
}

export function ConnectionPanel({
  connection,
  canEdit,
  busy,
  onAction,
}: {
  connection: Connection | null;
  canEdit: boolean;
  busy: boolean;
  onAction: (
    action: "save" | "remove" | "test",
    input?: Record<string, unknown>,
  ) => void;
}) {
  const { t, code, date } = useLabels();
  const [address, setAddress] = useState(connection?.baseUrl ?? "");
  const [enabled, setEnabled] = useState(connection?.enabled ?? true);
  const [confirm, setConfirm] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  const confirmedTarget = useRef<HTMLElement | null>(null);
  const needsKey =
    !connection?.hasKey ||
    address.trim().replace(/\/+$/, "") !== connection.baseUrl;
  return (
    <Panel
      title={connection?.name ?? t("downloadService.title")}
      description={t("downloadService.category")}
      actions={
        canEdit ? (
          <div className="flex flex-wrap gap-2">
            {connection ? (
              <>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={busy}
                  ref={busy ? undefined : restoreServiceFocus}
                  onClick={() => onAction("test")}
                >
                  {t("label.testConnection")}
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={busy}
                  ref={trigger}
                  onClick={() => setConfirm(true)}
                >
                  {t("label.remove")}
                </Button>
              </>
            ) : null}
            <Button
              size="sm"
              ref={busy ? undefined : restoreServiceFocus}
              form="service-connection"
              type="submit"
              disabled={busy}
            >
              {t("label.save")}
            </Button>
          </div>
        ) : null
      }
    >
      {!connection ? (
        <p className="mb-4">{t("downloadService.configure")}</p>
      ) : null}
      {canEdit ? (
        <form
          id="service-connection"
          onSubmit={(event) => {
            event.preventDefault();
            const data = new FormData(event.currentTarget);
            const apiKey = data.get("apiKey");
            onAction("save", {
              name: data.get("name"),
              baseUrl: address,
              enabled,
              ...(apiKey ? { apiKey } : {}),
            });
            const field = event.currentTarget.elements.namedItem("apiKey");
            if (field instanceof HTMLInputElement) field.value = "";
          }}
        >
          <fieldset
            ref={busy ? undefined : restoreServiceFocus}
            disabled={busy}
            className="grid min-w-0 gap-4 md:grid-cols-3"
          >
            <div className="space-y-1.5">
              <Label htmlFor="service-name">{t("label.name")}</Label>
              <Input
                required
                id="service-name"
                name="name"
                maxLength={120}
                defaultValue={connection?.name}
              />
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="service-address">
                {t("downloadService.address")}
              </Label>
              <Input
                required
                id="service-address"
                type="url"
                autoComplete="off"
                maxLength={2048}
                value={address}
                onChange={(event) => setAddress(event.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="service-key">{t("downloadService.key")}</Label>
              <Input
                id="service-key"
                name="apiKey"
                required={needsKey}
                maxLength={4096}
                type="password"
                autoComplete="new-password"
                aria-describedby="service-key-help"
              />
              <p id="service-key-help" className={muted}>
                {needsKey
                  ? t("downloadService.keyNeeded")
                  : t("lists.providerSettings.secretStored")}
              </p>
            </div>
            <div className="flex items-center gap-2">
              <Switch
                id="service-enabled"
                checked={enabled}
                onCheckedChange={setEnabled}
              />
              <Label htmlFor="service-enabled">{t("label.enabled")}</Label>
            </div>
          </fieldset>
        </form>
      ) : connection ? (
        <p>{connection.baseUrl}</p>
      ) : null}
      {/^http:/i.test(address.trim()) ? (
        <p role="status" className="mt-2 text-[var(--scry-warning-text)]">
          {t("downloadService.http")}
        </p>
      ) : null}
      {connection?.resultCode ? (
        <p className="mt-2">
          {t("label.testConnection")} · {code(connection.resultCode)} ·{" "}
          {t("downloadService.since", { time: date(connection.checkedAt) })}
        </p>
      ) : null}
      <ConfirmDialog
        open={confirm}
        title={t("downloadService.remove")}
        description={connection?.name ?? ""}
        confirmLabel={t("label.remove")}
        cancelLabel={t("label.cancel")}
        onCancel={() => setConfirm(false)}
        onCloseAutoFocus={(event) => {
          restoreRemovalFocus(event, confirmedTarget.current);
          confirmedTarget.current = null;
        }}
        onConfirm={() => {
          confirmedTarget.current =
            trigger.current?.closest<HTMLElement>("[data-service-focus]") ??
            null;
          setConfirm(false);
          onAction("remove");
        }}
      />
    </Panel>
  );
}

export function HealthPanel({ health }: { health: Health }) {
  const { t, code, date, size, count, duration } = useLabels();
  const { service, session, drive, disk, inventory } = health.checks;
  const checks = [
    {
      label: t("downloadService.title"),
      check: service,
      detail: [
        code(service.batch),
        t("downloadService.failed"),
        count(service.failedTitles),
        duration(service.quietSeconds),
      ],
    },
    { label: t("downloadService.session"), check: session, detail: [] },
    {
      label: t("settings.googleDrive"),
      check: drive,
      detail: [
        t("downloadService.failed"),
        count(drive.failedTitles),
        t("downloadService.lastUpload"),
        date(drive.lastUploadAt),
      ],
    },
    {
      label: t("downloadService.disk"),
      check: disk,
      detail: [
        t("downloadService.free"),
        size(disk.freeBytes),
        t("downloadService.threshold"),
        size(disk.limitBytes),
      ],
    },
    {
      label: t("downloadService.inventory"),
      check: inventory,
      detail: [t("title.files"), count(inventory.files)],
    },
  ];
  return (
    <>
      <dl className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        {[
          [t("settings.proxyHealth"), code(health.state)],
          [t("title.files"), count(inventory.files)],
          [t("downloadService.failed"), count(service.failedTitles)],
          [t("downloadService.free"), size(disk.freeBytes)],
        ].map(([label, value]) => (
          <div
            key={label}
            className="rounded-xl border border-[var(--scry-line2)] bg-[var(--scry-card2)] p-3"
          >
            <dt className={muted}>{label}</dt>
            <dd className="mt-1 text-lg font-semibold tabular-nums">{value}</dd>
          </div>
        ))}
      </dl>
      <Panel
        flush
        title={t("settings.proxyHealth")}
        description={date(health.checkedAt)}
      >
        <ul>
          {checks.map(({ label, check, detail }) => (
            <li className={rowClass} key={label}>
              <div className="flex flex-wrap items-center gap-2 font-medium">
                {label}
                <Status state={check.state} text={code(check.state)} />
              </div>
              <div className={muted}>
                {[code(check.code), ...detail]
                  .filter((v) => v !== null)
                  .join(" · ")}
              </div>
            </li>
          ))}
        </ul>
      </Panel>
    </>
  );
}

export function ScanPanel({ scans }: { scans: Scans }) {
  const { t, code, date, count } = useLabels();
  const names = {
    full: t("downloadService.full"),
    daily: t("downloadService.daily"),
    reopen: t("downloadService.reopen"),
  };
  return (
    <Panel flush title={t("downloadService.scans")}>
      <ul>
        {(["full", "daily", "reopen"] as const).map((kind) => {
          const run = scans[kind];
          const percent = progress(run.done, run.total);
          return (
            <li key={kind} className={rowClass}>
              <div className="flex flex-wrap items-center gap-2 font-medium">
                {names[kind]}
                <Status state={run.state} text={code(run.state)} />
              </div>
              {percent !== null ? (
                <Progress
                  className="h-1.5"
                  value={percent}
                  aria-label={names[kind]}
                />
              ) : null}
              <p>
                {count(run.done)} /{" "}
                {run.totalIsEstimate && run.total !== null ? "≈" : ""}
                {count(run.total)} · {code(run.unit)}
              </p>
              <p className={muted}>
                {t("jobs.custom.started")} · {date(run.startedAt)} ·{" "}
                {t("jobs.status.completed")} · {date(run.finishedAt)} ·{" "}
                {t("jobs.column.nextRun")} · {date(run.nextAt)}
              </p>
              {"lastProgressAt" in run ? (
                <p className={muted}>
                  {t("queue.progress")} · {date(run.lastProgressAt)}
                </p>
              ) : null}
              {"titles" in run
                ? run.titles.map((item) => (
                    <p key={item.status}>
                      {code(item.status)} · {count(item.count)}
                    </p>
                  ))
                : null}
            </li>
          );
        })}
      </ul>
    </Panel>
  );
}

export function DownloadPanels({
  data,
  busy = false,
  paged,
  go,
}: {
  data: Downloads;
  busy?: boolean;
  paged: boolean;
  go: (cursor: string | null) => void;
}) {
  const { t, code, date, size, missing, count } = useLabels();
  const { queue, inProgress } = data;
  return (
    <div
      ref={restoreServiceFocus}
      className="grid gap-4 lg:grid-cols-[minmax(0,1.6fr)_minmax(0,1fr)]"
    >
      <Panel
        flush
        title={t("downloadService.now") + " (" + count(inProgress.length) + ")"}
      >
        {!inProgress.length ? (
          <p className={rowClass}>{t("downloadService.empty")}</p>
        ) : null}
        <ul>
          {inProgress.map((item) => {
            const value = progress(item.bytesDone, item.bytesTotal);
            return (
              <li key={item.path} className={rowClass}>
                <div className="flex flex-wrap items-baseline justify-between gap-2 font-medium">
                  <span>{item.path}</span>
                  <Status state={item.stage} text={code(item.stage)} />
                </div>
                {value !== null ? (
                  <Progress
                    value={value}
                    className="h-1.5"
                    aria-label={item.path}
                  />
                ) : null}
                <p className={muted}>
                  {value !== null ? count(value) + "% · " : null}
                  {size(item.bytesDone)} / {size(item.bytesTotal)} ·{" "}
                  {item.bytesPerSecond === null
                    ? missing
                    : size(item.bytesPerSecond) + "/s"}
                </p>
              </li>
            );
          })}
        </ul>
      </Panel>
      <Panel
        flush
        data-service-focus
        tabIndex={-1}
        aria-label={t("nzb.queue")}
        aria-busy={busy}
        title={t("nzb.queue") + " (" + count(queue.total) + ")"}
        actions={
          <div className="flex flex-wrap gap-2">
            {paged ? (
              <Button
                ref={restoreServiceFocus}
                aria-disabled={busy}
                size="sm"
                variant="outline"
                onClick={() => {
                  if (!busy) go(null);
                }}
              >
                {t("label.refresh")}
              </Button>
            ) : null}
            {queue.next !== null ? (
              <Button
                ref={restoreServiceFocus}
                aria-disabled={busy}
                size="sm"
                onClick={() => {
                  if (!busy) go(queue.next);
                }}
              >
                {t("pendingImports.next")}
              </Button>
            ) : null}
          </div>
        }
      >
        {!queue.items.length ? (
          <p className={rowClass}>{t("downloadService.empty")}</p>
        ) : null}
        <ol>
          {queue.items.map((item) => (
            <li key={item.source} className={rowClass}>
              <span className="font-medium">{item.source}</span>
              <p className={muted}>
                {code(item.status)} · {date(item.since)}
              </p>
            </li>
          ))}
        </ol>
      </Panel>
    </div>
  );
}

export function LogPanel({ logs }: { logs: Logs }) {
  const { t, code, date } = useLabels();
  return (
    <Panel flush title={t("downloadService.logs")}>
      {!logs.items.length ? (
        <p className={rowClass}>{t("downloadService.empty")}</p>
      ) : null}
      <ol>
        {logs.items.map((line, index) => (
          <li key={line.at + "-" + index} className={rowClass}>
            <div className="flex flex-wrap items-center gap-2">
              <time className={muted} dateTime={line.at}>
                {date(line.at)}
              </time>
              <Status state={line.level} text={code(line.level)} />
              <span>{line.source}</span>
            </div>
            <p>{line.message}</p>
          </li>
        ))}
      </ol>
    </Panel>
  );
}
