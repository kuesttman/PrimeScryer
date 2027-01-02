import { useState } from "react";
import {
  Check,
  CircleHelp,
  Clock,
  LoaderCircle,
  Pause,
  TriangleAlert,
  X,
} from "lucide-react";
import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { CheckboxField } from "@/components/ui/checkbox";
import { useTranslate } from "@/lib/context/translate-context";
import { stopLeavingMutation } from "@/lib/graphql/telegram";
import type { RunAction } from "@/lib/hooks/use-telegram";
import {
  clock,
  errorKey,
  leaveRequest,
  restoreTelegramFocus,
  type Channel,
  type Departures,
} from "@/lib/utils/telegram";

type Format = (value: number) => string;

export function LeaveDialog({
  channels,
  format,
  onConfirm,
  onCancel,
}: {
  channels: Channel[];
  format: Format;
  onConfirm: (request: ReturnType<typeof leaveRequest>) => void;
  onCancel: () => void;
}) {
  const t = useTranslate();
  const [includeSources, setIncludeSources] = useState(false);
  const sources = channels.filter((channel) => channel.enabled).length;
  const request = leaveRequest(channels, includeSources);
  return (
    <ConfirmDialog
      open
      title={t("telegram.leave.title")}
      description={t("telegram.leave.warning")}
      confirmLabel={t("telegram.leave.confirm")}
      cancelLabel={t("label.cancel")}
      confirmDisabled={!request.length}
      onConfirm={() => onConfirm(request)}
      onCancel={onCancel}
    >
      <div className="space-y-3 text-sm [overflow-wrap:anywhere]">
        {sources > 0 && (
          <div className="space-y-2 rounded-lg border border-[var(--scry-warning-border)] p-3">
            <p className="text-[var(--scry-warning-text)]">
              {t("telegram.leave.sources", { count: format(sources) })}
            </p>
            <CheckboxField
              id="tg-leave-sources"
              label={t("telegram.leave.include")}
              checked={includeSources}
              onCheckedChange={(checked) => setIncludeSources(checked === true)}
            />
          </div>
        )}
        <p role="status" className="font-medium tabular-nums">
          {t("telegram.leave.count", { count: format(request.length) })}
        </p>
        <ul
          tabIndex={0}
          aria-label={t("telegram.channels")}
          className="max-h-60 divide-y overflow-y-auto rounded-lg border focus-visible:outline-2 focus-visible:outline-[var(--scry-accent-ring)]"
        >
          {channels.map((channel) => {
            const stays = channel.enabled && !includeSources;
            return (
              <li
                key={channel.id}
                className="flex flex-wrap items-center gap-2 px-3 py-2"
              >
                <bdi className={stays ? "text-muted-foreground" : undefined}>
                  {channel.name}
                </bdi>
                {channel.enabled && (
                  <Badge tone="warning">{t("telegram.leave.source")}</Badge>
                )}
                {stays && (
                  <Badge tone="outline">{t("telegram.leave.stays")}</Badge>
                )}
              </li>
            );
          })}
        </ul>
      </div>
    </ConfirmDialog>
  );
}

const outcomes = {
  PENDING: { key: "telegram.leave.pending", tone: "neutral", icon: Clock },
  LEFT: { key: "telegram.leave.left", tone: "positive", icon: Check },
  LEFT_UNSAVED: {
    key: "telegram.leave.unsaved",
    tone: "warning",
    icon: TriangleAlert,
  },
  ALREADY_ABSENT: { key: "telegram.leave.already", tone: "info", icon: Check },
  REFUSED: { key: "telegram.leave.refused", tone: "warning", icon: X },
  UNKNOWN: {
    key: "telegram.leave.unknown",
    tone: "warning",
    icon: CircleHelp,
  },
  POSTPONED: { key: "telegram.leave.postponed", tone: "warning", icon: Pause },
} as const;

/** The latest batch, one line for each chat. */
export function TelegramDepartures({
  departures: { running, channels },
  busy,
  run,
  format,
  onDismiss,
}: {
  departures: Departures;
  busy: boolean;
  run: RunAction;
  format: Format;
  onDismiss: () => void;
}) {
  const t = useTranslate();
  const done = channels.filter(({ status }) => status !== "PENDING").length;
  return (
    <section
      aria-label={t("telegram.leave.results")}
      className="space-y-3 rounded-xl border bg-muted/40 p-3 text-sm"
    >
      <div className="flex flex-wrap items-center gap-3">
        {running && (
          <LoaderCircle
            aria-hidden
            className="size-4 motion-safe:animate-spin"
          />
        )}
        <div className="flex min-w-0 flex-1 flex-wrap gap-x-3">
          <h3 className="font-medium">{t("telegram.leave.results")}</h3>
          <span role="status" className="tabular-nums">
            {t("telegram.leave.progress", {
              done: format(done),
              total: format(channels.length),
            })}
          </span>
        </div>
        {/* One button, so that focus stays when the batch ends. */}
        <Button
          size="sm"
          variant="outline"
          ref={restoreTelegramFocus}
          aria-disabled={busy}
          className="aria-disabled:opacity-50"
          onClick={() => {
            if (busy) return;
            if (running) void run(stopLeavingMutation);
            else onDismiss();
          }}
        >
          {t(running ? "label.cancel" : "label.dismiss")}
        </Button>
      </div>
      <ul
        tabIndex={0}
        aria-label={t("telegram.channels")}
        className="max-h-72 divide-y overflow-y-auto rounded-lg border bg-card focus-visible:outline-2 focus-visible:outline-[var(--scry-accent-ring)]"
      >
        {channels.map(({ id, name, status, code, waitSeconds }) => {
          const { key, tone, icon: Icon } = outcomes[status];
          return (
            <li
              key={id}
              className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2"
            >
              <bdi className="min-w-0 flex-1 basis-40">{name}</bdi>
              <Badge tone={tone}>
                <Icon aria-hidden className="size-3" />
                {t(key)}
              </Badge>
              {code && (
                <span className="basis-full text-xs text-muted-foreground">
                  {waitSeconds
                    ? t("telegram.wait", { time: clock(waitSeconds) })
                    : t(errorKey(code))}
                </span>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
