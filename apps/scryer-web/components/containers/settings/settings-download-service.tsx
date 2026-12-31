import { useEffect, useRef, useState } from "react";
import { useClient, type CombinedError } from "urql";
import { UnderlineFilterButton } from "@/components/common/underline-filter-button";
import { SingleSelectField } from "@/components/ui/select";
import {
  ConnectionPanel,
  ServiceError,
  HealthPanel,
  ScanPanel,
  DownloadPanels,
  LogPanel,
} from "@/components/views/settings/download-service";
import { useTranslate } from "@/lib/context/translate-context";
import * as operations from "@/lib/graphql/download-service";
import {
  type Area,
  type Connection,
  type Health,
  type Downloads,
  type Logs,
  type Scans,
  type Snapshot,
  refreshLogs,
  mergeSnapshot,
  watchSnapshots,
  serviceLoading,
  queuePage,
  codeText,
} from "@/lib/utils/download-service";

function failure(error: CombinedError) {
  const extensions = error.graphQLErrors[0]?.extensions;
  const code =
    extensions?.serviceCode ?? extensions?.reason ?? extensions?.code;
  return typeof code === "string" ? code : "DOWNLOAD_SERVICE_UNREACHABLE";
}

function useService(
  area: Area,
  cursor: string | null,
  level: string,
  revision: number,
) {
  const client = useClient();
  const [snapshot, setSnapshot] = useState<Snapshot>({});
  // The parent remounts this area when the level changes. A retry keeps
  // the last successful cursor, even if that page contained no lines.
  const logTail = useRef<Logs | undefined>(undefined);
  useEffect(() => {
    const options = { requestPolicy: "network-only" as const };
    return watchSnapshots(
      document,
      area,
      async (active) => {
        const next: Snapshot = {};
        if (area === "health") {
          const config = await client
            .query<{ downloadServiceConnection: Connection | null }>(
              operations.connectionQuery,
              {},
              options,
            )
            .toPromise();
          if (!active()) return;
          if (config.error) {
            return { error: failure(config.error) };
          }
          next.connection = config.data?.downloadServiceConnection ?? null;
          if (!next.connection?.enabled || document.hidden) return next;
          const connection = next.connection;
          setSnapshot((previous) =>
            previous.connection?.baseUrl === connection.baseUrl
              ? { ...previous, connection }
              : { connection },
          );
          const result = await client
            .query<{ downloadServiceHealth: Health }>(
              operations.healthQuery,
              {},
              options,
            )
            .toPromise();
          if (result.error) next.error = failure(result.error);
          else next.health = result.data?.downloadServiceHealth;
        } else if (area === "scans") {
          const result = await client
            .query<{ downloadServiceScans: Scans }>(
              operations.scansQuery,
              {},
              options,
            )
            .toPromise();
          if (result.error) next.error = failure(result.error);
          else next.scans = result.data?.downloadServiceScans;
        } else if (area === "downloads") {
          const result = await client
            .query<{ downloadServiceDownloads: Downloads }>(
              operations.downloadsQuery,
              { after: cursor },
              options,
            )
            .toPromise();
          if (result.error) next.error = failure(result.error);
          else if (result.data) {
            next.downloads = result.data.downloadServiceDownloads;
            next.downloadCursor = cursor;
          } else next.error = "DOWNLOAD_SERVICE_CONTRACT";
        } else {
          const result = await refreshLogs(
            logTail.current,
            async (after, limit) => {
              const page = await client
                .query<{ downloadServiceLogs: Logs }>(
                  operations.logsQuery,
                  { after, level, limit },
                  options,
                )
                .toPromise();
              if (page.error) return failure(page.error);
              return (
                page.data?.downloadServiceLogs ?? "DOWNLOAD_SERVICE_CONTRACT"
              );
            },
            () => active() && !document.hidden,
          );
          if (!active()) return;
          logTail.current = result.logs;
          Object.assign(next, result);
        }
        return next;
      },
      (next) => {
        if (area === "downloads" && next.error)
          next.failedPage = { cursor, revision };
        setSnapshot((previous) => mergeSnapshot(previous, next));
      },
    );
  }, [client, area, cursor, level, revision]);
  return snapshot;
}

function ServiceArea({
  area,
  canEdit,
  cursor,
  go,
  level,
}: {
  area: Area;
  canEdit: boolean;
  cursor: string | null;
  go: (after: string | null) => void;
  level: string;
}) {
  const client = useClient();
  const t = useTranslate();
  const [revision, reload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const snapshot = useService(area, cursor, level, revision);
  const { connection, health, scans, downloads, logs, moreLogs, error } =
    snapshot;
  const page = queuePage(snapshot, cursor, revision);
  async function change(
    action: "save" | "test" | "remove",
    input?: Record<string, unknown>,
  ) {
    if (!canEdit || busy) return;
    setBusy(true);
    setNotice(null);
    try {
      const mutation =
        action === "test"
          ? operations.testMutation
          : action === "remove"
            ? operations.removeMutation
            : connection
              ? operations.updateMutation
              : operations.createMutation;
      const result = await client
        .mutation<{ testDownloadService?: string }>(
          mutation,
          input ? { input } : {},
        )
        .toPromise();
      if (result.error) {
        setNotice(codeText(t, failure(result.error)));
        return;
      }
      setNotice(
        result.data?.testDownloadService
          ? codeText(t, result.data.testDownloadService)
          : t("setup.saved"),
      );
      // A test already read health. The normal minute refresh picks up
      // its timestamp without another immediate call to the service.
      if (action !== "test") reload((n) => n + 1);
    } catch {
      setNotice(t("error.fallback.connectionFailed"));
    } finally {
      setBusy(false);
    }
  }
  return (
    <>
      {serviceLoading(snapshot) ? (
        <p role="status">{t("label.loading")}</p>
      ) : null}
      {notice ? <p role="status">{notice}</p> : null}
      {connection !== undefined ? (
        <ConnectionPanel
          key={JSON.stringify([
            connection?.name,
            connection?.baseUrl,
            connection?.enabled,
            connection?.hasKey,
          ])}
          connection={connection}
          canEdit={canEdit}
          busy={busy}
          onAction={change}
        />
      ) : null}
      {connection && !connection.enabled ? <p>{t("label.disabled")}</p> : null}
      {error && !page.busy ? (
        <ServiceError
          error={error}
          paged={cursor !== null && !page.paged}
          retry={() => reload((n) => n + 1)}
          go={go}
        />
      ) : null}
      {health ? <HealthPanel health={health} /> : null}
      {scans ? <ScanPanel scans={scans} /> : null}
      {downloads ? (
        <DownloadPanels
          data={downloads}
          paged={page.paged}
          busy={page.busy}
          go={(after) => {
            if (after === cursor) reload((n) => n + 1);
            else go(after);
          }}
        />
      ) : null}
      {moreLogs ? <p role="status">{t("downloadService.moreLogs")}</p> : null}
      {logs ? <LogPanel logs={logs} /> : null}
    </>
  );
}

export default function SettingsDownloadService({
  canEdit,
}: {
  canEdit: boolean;
}) {
  const t = useTranslate();
  const [area, setArea] = useState<Area>("health");
  const [cursor, go] = useState<string | null>(null);
  const [level, setLevel] = useState("info");
  const areas = {
    health: t("downloadService.health"),
    scans: t("downloadService.scans"),
    downloads: t("downloadService.downloads"),
    logs: t("downloadService.logs"),
  };
  return (
    <div className="min-w-0 space-y-4 text-sm [overflow-wrap:anywhere]">
      <p className="text-[var(--scry-muted3)]">
        {t("downloadService.commands")}
      </p>
      <div
        role="group"
        aria-label={t("downloadService.title")}
        className="flex flex-wrap border-b border-[var(--scry-border3)]"
      >
        {(Object.keys(areas) as Area[]).map((id) => (
          <UnderlineFilterButton
            key={id}
            label={areas[id]}
            selected={area === id}
            onClick={() => {
              setArea(id);
              go(null);
            }}
          />
        ))}
      </div>
      {area === "logs" ? (
        <SingleSelectField
          id="service-level"
          label={t("downloadService.minimum")}
          value={level}
          onValueChange={setLevel}
          options={["info", "warning", "error"].map((value) => ({
            value,
            label: codeText(t, value),
          }))}
        />
      ) : null}
      <div
        data-service-focus
        tabIndex={-1}
        role="region"
        aria-label={areas[area]}
        className="min-w-0 space-y-4"
      >
        <ServiceArea
          key={JSON.stringify([area, level])}
          area={area}
          canEdit={canEdit}
          cursor={cursor}
          go={go}
          level={level}
        />
      </div>
    </div>
  );
}
