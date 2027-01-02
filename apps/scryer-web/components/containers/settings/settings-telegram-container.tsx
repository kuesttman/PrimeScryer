import { useEffect, useMemo, useState } from "react";
import { LoaderCircle } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { TelegramConnection } from "@/components/views/settings/telegram/connection";
import { TelegramFiles } from "@/components/views/settings/telegram/files";
import { TelegramChannels } from "@/components/views/settings/telegram/channels";
import { TelegramDepartures } from "@/components/views/settings/telegram/leave";
import { useTranslate } from "@/lib/context/translate-context";
import { stopMutation } from "@/lib/graphql/telegram";
import { useTelegram } from "@/lib/hooks/use-telegram";
import {
  clock,
  discoveryProgress,
  errorKey,
  remaining,
  restoreTelegramFocus,
} from "@/lib/utils/telegram";

export function SettingsTelegramContainer({
  canManageSystemSettings,
  canManageCatalogSettings,
  uiLanguage,
}: {
  canManageSystemSettings: boolean;
  canManageCatalogSettings: boolean;
  uiLanguage: string;
}) {
  const format = useMemo(
    () => new Intl.NumberFormat(uiLanguage.replace("_", "-")).format,
    [uiLanguage],
  );
  const t = useTranslate();
  const {
    status,
    tab,
    setTab,
    visible,
    run,
    busy,
    readError,
    actionError,
    retry,
    client,
    inventoryVersion,
  } = useTelegram(canManageSystemSettings, canManageCatalogSettings);
  const [now, setNow] = useState(Date.now);
  const [dismissed, setDismissed] = useState<string | null>(null);
  const departures = status?.telegramDepartures;
  const login = status?.telegramLogin;
  const discovery = status?.telegramDiscovery;
  const waiting = remaining(discovery?.waitUntil ?? null, now);
  const ticking = visible && (!!waiting || (!!login && login.phase !== "IDLE"));
  useEffect(() => {
    if (!ticking) return;
    const tick = () => setNow(Date.now());
    tick();
    const timer = setInterval(tick, 1000);
    return () => clearInterval(timer);
  }, [ticking, visible, discovery?.waitUntil, login?.phase]);
  const pending = status?.telegramConnection.revocationPending;
  const connected = status?.telegramConnection.connected && !pending;
  const warning = status?.telegramConnection.lastError ?? discovery?.error;
  const error =
    readError ??
    actionError ??
    (warning && (!login || login.phase === "IDLE") && !discovery?.running
      ? errorKey(warning)
      : null);
  const canBrowse =
    canManageCatalogSettings && (!canManageSystemSettings || connected);
  const channels = status && (
    <TelegramChannels
      client={client}
      visible={visible}
      discovery={status.telegramDiscovery}
      departures={departures}
      version={inventoryVersion}
      busy={busy}
      run={run}
      waiting={!!waiting}
      connected={!!connected}
      format={format}
      refreshStatus={retry}
    />
  );
  return (
    <div
      data-telegram-focus
      tabIndex={-1}
      role="region"
      aria-label={t("settings.telegram")}
      className="min-w-0 space-y-4 [overflow-wrap:anywhere]"
    >
      {error &&
        !(pending && error === "telegram.refusal.logoutUnconfirmed") && (
          <div
            role="alert"
            className="flex flex-wrap items-center gap-3 text-sm text-[var(--scry-danger-text)]"
          >
            {t(error)}
            {readError && (
              <Button
                ref={restoreTelegramFocus}
                size="sm"
                variant="outline"
                onClick={retry}
              >
                {t("label.retry")}
              </Button>
            )}
          </div>
        )}
      {canManageCatalogSettings && !status && !error && (
        <p role="status">{t("label.loading")}</p>
      )}
      {(status || !canManageCatalogSettings) && (
        <>
          {discovery?.running && (
            <div className="flex flex-wrap items-center gap-3 rounded-xl border bg-muted/40 p-3 text-sm">
              <LoaderCircle
                aria-hidden
                className="size-4 motion-safe:animate-spin"
              />
              <span role="status" className="flex-1">
                {t(
                  "telegram.progress",
                  discoveryProgress(discovery.processed, format),
                )}
              </span>
              <Button
                size="sm"
                variant="outline"
                ref={busy ? undefined : restoreTelegramFocus}
                disabled={busy}
                onClick={() => void run(stopMutation)}
              >
                {t("label.cancel")}
              </Button>
            </div>
          )}
          {waiting > 0 && (
            <p
              role="timer"
              className="text-sm tabular-nums text-[var(--scry-warning-text)]"
            >
              {t("telegram.wait", { time: clock(waiting) })}
            </p>
          )}
          {departures?.startedAt && departures.startedAt !== dismissed && (
            <TelegramDepartures
              departures={departures}
              busy={busy}
              run={run}
              format={format}
              onDismiss={() => setDismissed(departures.startedAt)}
            />
          )}
          {status && !canManageSystemSettings ? (
            <>
              {!connected && !pending && (
                <p
                  role="status"
                  className="text-sm text-[var(--scry-warning-text)]"
                >
                  {t("telegram.disconnected")}
                </p>
              )}
              {pending && (
                <p
                  role="alert"
                  className="text-sm text-[var(--scry-warning-text)]"
                >
                  {t("telegram.refusal.logoutUnconfirmed")}
                </p>
              )}
            </>
          ) : null}
          <Tabs value={tab} onValueChange={setTab}>
            <TabsList
              aria-label={t("settings.telegram")}
              className="mb-2 flex h-auto flex-wrap justify-start rounded-none border-b bg-transparent p-0"
            >
              {status && canManageSystemSettings && (
                <TabsTrigger className={tabStyle} value="connection">
                  {t("profile.linkedAccountConnection")}
                </TabsTrigger>
              )}
              <TabsTrigger
                className={tabStyle}
                value="channels"
                disabled={!canBrowse}
              >
                {t("telegram.channels")}
              </TabsTrigger>
              <TabsTrigger
                className={tabStyle}
                value="files"
                disabled={!canBrowse}
              >
                {t("telegram.files")}
              </TabsTrigger>
            </TabsList>
            {status && canManageSystemSettings && (
              <TabsContent
                data-telegram-focus
                value="connection"
                className={panelStyle}
              >
                <TelegramConnection
                  status={status}
                  run={run}
                  busy={busy}
                  waiting={!!waiting}
                  now={now}
                />
              </TabsContent>
            )}
            <TabsContent value="channels" className={panelStyle}>
              {canBrowse && channels}
            </TabsContent>
            <TabsContent value="files" className={panelStyle}>
              {canBrowse && (
                <TelegramFiles
                  client={client}
                  visible={visible}
                  format={format}
                />
              )}
            </TabsContent>
          </Tabs>
        </>
      )}
    </div>
  );
}

const tabStyle =
  "rounded-none border-b-2 border-transparent py-3 text-sm data-[state=active]:border-primary data-[state=active]:bg-transparent data-[state=active]:text-foreground data-[state=active]:shadow-none";

const panelStyle =
  "rounded-xl focus-visible:ring-2 focus-visible:ring-[var(--scry-accent-ring)] focus-visible:ring-offset-2";
