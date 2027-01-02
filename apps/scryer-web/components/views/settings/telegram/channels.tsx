import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Search } from "lucide-react";
import type { Client } from "@urql/core";
import { Panel } from "@/components/common/panel";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import {
  SingleSelectField,
  Select,
  SelectContent,
  SelectTrigger,
  SelectValue,
  SelectItem,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { LeaveDialog } from "@/components/views/settings/telegram/leave";
import { useTranslate } from "@/lib/context/translate-context";
import { useFacets } from "@/lib/facets/use-facets";
import * as api from "@/lib/graphql/telegram";
import { useInventory, type RunAction } from "@/lib/hooks/use-telegram";
import {
  destinationChoices,
  historyState,
  levels,
  canSuggest,
  selectedSuggestions,
  restoreTelegramFocus,
  TELEGRAM_REASON_KEYS,
  type Channel,
  type Cursor,
  type Departures,
  type Filters,
  type Library,
  type TelegramStatus,
} from "@/lib/utils/telegram";
import { PANEL_INSET_CLASS } from "@/lib/utils/panel-styles";

const levelKeys = {
  SUGGESTED: "telegram.suggested",
  MAYBE: "telegram.maybe",
  NONE: "telegram.none",
};

function Destination({
  channel,
  libraries,
  disabled,
  run,
}: {
  channel: Channel;
  libraries: Map<string, Library>;
  disabled: boolean;
  run: RunAction;
}) {
  const t = useTranslate();
  const { isVisible } = useFacets();
  const [open, setOpen] = useState(false);
  const saved = channel.libraryId;
  const label = t("move.destinationLibrary");
  const name = saved ? (libraries.get(saved)?.name ?? saved) : t("label.none");
  return (
    <div className="min-w-0 flex-1 basis-44 space-y-1 sm:max-w-60">
      <span className="text-xs text-muted-foreground">{label}</span>
      <Select
        open={open}
        onOpenChange={(next) => setOpen(next && !disabled)}
        value={saved ?? "none"}
        onValueChange={(value) =>
          !disabled &&
          void run(api.libraryMutation, {
            id: channel.id,
            libraryId: value === "none" ? null : value,
          })
        }
      >
        <SelectTrigger
          className="w-full min-w-0 aria-disabled:opacity-55"
          aria-disabled={disabled}
          title={name}
          aria-label={label + " · " + channel.name}
        >
          <SelectValue>
            <span className="truncate">{name}</span>
          </SelectValue>
        </SelectTrigger>
        {open && (
          <SelectContent
            position="popper"
            className="max-w-[var(--radix-select-trigger-width)]"
          >
            <SelectItem value="none">{t("label.none")}</SelectItem>
            {destinationChoices(libraries.values(), saved, isVisible).map(
              (lib) => (
                <SelectItem
                  key={lib.id}
                  value={lib.id}
                  className="[&>span]:min-w-0"
                >
                  <span className="truncate" title={lib.name}>
                    {lib.name}
                  </span>
                </SelectItem>
              ),
            )}
          </SelectContent>
        )}
      </Select>
    </div>
  );
}

function Evidence({
  channel,
  connected,
  format,
}: {
  channel: Channel;
  connected: boolean;
  format: Props["format"];
}) {
  const t = useTranslate();
  const chip = "max-w-full whitespace-normal";
  const state = historyState(channel, connected);
  return (
    <div className="min-w-0 flex-1 basis-64 space-y-1.5">
      <div className="flex flex-wrap items-center gap-2">
        <bdi className="font-medium">{channel.name}</bdi>
        {channel.username && (
          <bdi className="text-xs text-muted-foreground">
            @{channel.username}
          </bdi>
        )}
        <Badge tone="outline">
          {t(
            channel.kind === "GROUP"
              ? "telegram.reason.group"
              : "telegram.channel",
          )}
        </Badge>
        <Badge
          tone={
            channel.level === "SUGGESTED"
              ? "positive"
              : channel.level === "MAYBE"
                ? "info"
                : "neutral"
          }
          className={chip}
        >
          {t(
            channel.level === "SUGGESTED"
              ? "telegram.suggestedOne"
              : levelKeys[channel.level],
          )}
        </Badge>
        <Badge className={chip} tone={state.tone}>
          {t(state.key)}
        </Badge>
        {channel.archived && (
          <Badge tone="outline" className={chip}>
            {t("telegram.archived")}
          </Badge>
        )}
        {!channel.present && (
          <Badge tone="warning" className={chip}>
            {t("telegram.absent")}
          </Badge>
        )}
        {channel.restricted && (
          <Badge tone="warning" className={chip}>
            {t("telegram.restricted")}
          </Badge>
        )}
      </div>
      <div className="flex flex-wrap gap-x-3 text-xs text-muted-foreground tabular-nums">
        <span>
          {t("telegram.filesRead")} · {format(channel.history.filesRead)}
        </span>
        <span>
          {t("telegram.libraryMissing")} · {format(channel.missing)}
        </span>
      </div>
      {state.reason && (
        <p className="text-xs text-[var(--scry-warning-text)]">
          {t(state.reason)}
        </p>
      )}
      <div className="flex flex-wrap gap-1">
        {channel.reasons.map(({ code, count, total }) => {
          const key = Object.hasOwn(TELEGRAM_REASON_KEYS, code)
            ? TELEGRAM_REASON_KEYS[code]
            : null;
          if (!key || code === "TELEGRAM_GROUP") return null;
          const mediaCount =
            code === "TELEGRAM_VIDEOS" || code === "TELEGRAM_DOCUMENTS";
          const amount =
            total != null
              ? format(count) + "/" + format(total)
              : mediaCount && channel.inexact
                ? "≈" + format(count)
                : mediaCount || count > 1
                  ? format(count)
                  : null;
          return (
            <Badge className={chip} key={code}>
              {t(key)} {amount}
            </Badge>
          );
        })}
      </div>
    </div>
  );
}

type Props = {
  client: Client;
  visible: boolean;
  discovery: TelegramStatus["telegramDiscovery"];
  /** Absent when this operator cannot leave chats. */
  departures?: Departures;
  version: number;
  run: RunAction;
  busy: boolean;
  waiting: boolean;
  connected: boolean;
  format: (value: number) => string;
  refreshStatus: () => void;
};

export function TelegramChannels({
  client,
  visible,
  discovery,
  departures,
  version,
  run,
  busy,
  waiting,
  connected,
  format,
  refreshStatus,
}: Props) {
  const t = useTranslate();
  const [search, setSearch] = useState("");
  const [filters, setFilters] = useState<Filters>({});
  const [history, setHistory] = useState<Cursor[]>([]);
  const [excluded, setExcluded] = useState(() => new Set<string>());
  // Undefined outside the selection of chats to leave.
  const [picked, setPicked] = useState<ReadonlySet<string>>();
  const [confirming, setConfirming] = useState(false);
  const list = useRef<HTMLUListElement>(null);
  const keepListFocus = useCallback(
    (node: HTMLElement | null) => restoreTelegramFocus(node, list),
    [],
  );
  const navigating = useRef<HTMLButtonElement | null>(null);
  const navigate = (button: HTMLButtonElement, next: Cursor[]) => {
    navigating.current = button;
    // Only what is on screen can be picked.
    setPicked((prev) => prev && new Set());
    setHistory(next);
  };
  const cursor = history.at(-1) ?? null;
  const {
    counts,
    page,
    pageNumber,
    libraries,
    failure,
    refreshing,
    refreshPage,
  } = useInventory(
    client,
    visible,
    discovery,
    version,
    filters,
    cursor,
    history.length + 1,
    refreshStatus,
  );
  useLayoutEffect(() => {
    if (!navigating.current || !page || refreshing) return;
    const button = navigating.current;
    navigating.current = null;
    // Retry can already have moved focus to the list.
    if (
      button === document.activeElement ||
      document.activeElement === list.current
    ) {
      list.current?.focus({ preventScroll: true });
      list.current?.scrollIntoView({ block: "start" });
    }
  }, [page, refreshing]);
  const libraryMap = useMemo(
    () => new Map(libraries?.map((lib) => [lib.id, lib])),
    [libraries],
  );
  const rows = page?.rows ?? [];
  const leaving = !!departures?.running;
  const picking = connected && !!departures && !!picked;
  const selected = picking ? [] : selectedSuggestions(rows, excluded);
  const eligible = picking ? rows.filter((row) => row.present) : [];
  const chosen = eligible.filter((row) => picked?.has(row.id));
  const change = (delta: Filters) => {
    navigating.current = null;
    setPicked((prev) => prev && new Set());
    setFilters((previous) => ({ ...previous, ...delta }));
    setHistory([]);
  };
  const term = search.trim() || undefined;
  useEffect(() => {
    if (term === filters.search) return;
    const timer = setTimeout(() => change({ search: term }), 300);
    return () => clearTimeout(timer);
  }, [term, filters.search]);
  // Native disabled would blur the active control before the update returns.
  const blocked = busy || refreshing || term !== filters.search || !counts;
  const locked = blocked || leaving;
  const refreshDisabled = busy || discovery.running || leaving || waiting;
  const levelCounts = {
    SUGGESTED: counts?.suggested,
    MAYBE: counts?.maybe,
    NONE: counts?.none,
  };
  const all = { value: "all", label: t("label.all") };
  const summary = [
    ["telegram.channels", counts?.total],
    ["telegram.suggested", counts?.suggested],
    ["telegram.monitored", counts?.enabled],
    ["telegram.archivedChannels", counts?.archived],
    ["telegram.absent", counts?.absent],
  ] as const;

  return (
    <div className="space-y-4">
      <dl className="grid grid-cols-2 gap-3 lg:grid-cols-5">
        {summary.map(([key, value]) => (
          <div
            key={key}
            className={
              PANEL_INSET_CLASS + " p-3 first:col-span-2 lg:first:col-span-1"
            }
          >
            <dt className="text-xs text-muted-foreground">{t(key)}</dt>
            <dd className="mt-1 text-xl font-semibold tabular-nums">
              {value == null ? "—" : format(value)}
            </dd>
          </div>
        ))}
      </dl>
      <Panel
        flush
        data-telegram-focus
        tabIndex={-1}
        aria-label={t("telegram.inventory")}
        title={t("telegram.inventory")}
        description={
          <>
            {t("telegram.privacy")}
            {counts && counts.suggested > 0 && counts.absent > 0 && (
              <> {t("telegram.suggestionAvailability")}</>
            )}
          </>
        }
        actions={
          connected && (
            <div className="flex flex-wrap gap-2">
              {departures && (
                <Button
                  size="sm"
                  variant="outline"
                  className="h-auto max-w-full whitespace-normal"
                  onClick={() => setPicked(picking ? undefined : new Set())}
                >
                  {t(picking ? "label.cancel" : "telegram.leave.select")}
                </Button>
              )}
              <Button
                size="sm"
                variant="outline"
                ref={refreshDisabled ? undefined : restoreTelegramFocus}
                disabled={refreshDisabled}
                onClick={() => void run(api.refreshMutation)}
              >
                {t("telegram.refresh")}
              </Button>
            </div>
          )
        }
      >
        <div className="flex flex-wrap items-end gap-3 px-4 py-3">
          <div className="relative min-w-0 flex-1 basis-56">
            <Search
              aria-hidden
              className="absolute start-3 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
            />
            <Input
              type="search"
              maxLength={128}
              className="ps-9"
              aria-label={t("telegram.search")}
              placeholder={t("telegram.search")}
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
          </div>
          <SingleSelectField
            id="tg-level"
            label={t("telegram.level")}
            className="flex-1 basis-44"
            value={filters.level ?? "all"}
            options={[
              all,
              ...levels.map((value) => {
                const count = levelCounts[value];
                return {
                  value,
                  label:
                    t(levelKeys[value]) +
                    " · " +
                    (count == null ? "—" : format(count)),
                };
              }),
            ]}
            onValueChange={(v) =>
              change({ level: levels.find((l) => v === l) })
            }
          />
          <SingleSelectField
            id="tg-kind"
            label={t("label.type")}
            className="flex-1 basis-36"
            value={filters.kind ?? "all"}
            options={[
              all,
              { value: "CHANNEL", label: t("telegram.channel") },
              { value: "GROUP", label: t("telegram.reason.group") },
            ]}
            onValueChange={(v) =>
              change({ kind: v === "CHANNEL" || v === "GROUP" ? v : undefined })
            }
          />
          <SingleSelectField
            id="tg-archived"
            label={t("telegram.archived")}
            className="flex-1 basis-32"
            value={
              filters.archived === undefined ? "all" : String(filters.archived)
            }
            options={[
              all,
              { value: "true", label: t("label.yes") },
              { value: "false", label: t("label.no") },
            ]}
            onValueChange={(v) =>
              change({ archived: v === "all" ? undefined : v === "true" })
            }
          />
          <SingleSelectField
            id="tg-enabled"
            label={t("settings.requestPreviewMonitor")}
            className="flex-1 basis-36"
            value={
              filters.enabled === undefined ? "all" : String(filters.enabled)
            }
            options={[
              all,
              { value: "true", label: t("telegram.monitored") },
              { value: "false", label: t("telegram.unmonitored") },
            ]}
            onValueChange={(v) =>
              change({ enabled: v === "all" ? undefined : v === "true" })
            }
          />
        </div>
        {failure && (
          <p
            role="alert"
            className="flex flex-wrap items-center gap-2 px-4 py-2 text-sm text-[var(--scry-danger-text)]"
          >
            {t(failure.error!)}
            <Button
              ref={keepListFocus}
              variant="outline"
              size="sm"
              onClick={failure.retry}
            >
              {t("label.retry")}
            </Button>
          </p>
        )}
        {!failure && (!page || !rows.length) && (
          <p role="status" className="p-4 text-sm text-muted-foreground">
            {t(!page ? "label.loading" : "status.nothingFound")}
          </p>
        )}
        {picking && eligible.length > 0 && (
          <div
            ref={keepListFocus}
            className="flex flex-wrap items-center gap-x-4 gap-y-2 px-4 pb-3"
          >
            <label className="flex items-center gap-2 text-sm">
              <Checkbox
                aria-disabled={locked}
                className="aria-disabled:opacity-50"
                checked={
                  chosen.length === eligible.length ||
                  (chosen.length > 0 && "indeterminate")
                }
                onCheckedChange={(checked) =>
                  !locked &&
                  setPicked(
                    new Set(checked === true ? eligible.map((r) => r.id) : []),
                  )
                }
              />
              {t("telegram.leave.all")}
            </label>
            <span role="status" className="text-sm tabular-nums">
              {t("telegram.leave.total", { count: format(chosen.length) })}
            </span>
            <Button
              variant="destructive"
              className="h-auto max-w-full whitespace-normal aria-disabled:opacity-50"
              aria-haspopup="dialog"
              aria-disabled={locked || refreshDisabled || !chosen.length}
              onClick={() =>
                !locked &&
                !refreshDisabled &&
                chosen.length > 0 &&
                setConfirming(true)
              }
            >
              {t("telegram.leave.action")}
            </Button>
          </div>
        )}
        {confirming && chosen.length > 0 && (
          <LeaveDialog
            channels={chosen}
            format={format}
            onCancel={() => setConfirming(false)}
            onConfirm={(channels) => {
              setConfirming(false);
              void run(api.leaveMutation, { channels, confirmed: true });
            }}
          />
        )}
        {selected.length > 0 && (
          <div ref={keepListFocus} className="px-4 pb-3">
            <Button
              className="h-auto max-w-full whitespace-normal aria-disabled:opacity-50"
              aria-disabled={locked}
              onClick={() =>
                !locked && void run(api.suggestionsMutation, { ids: selected })
              }
            >
              {t("telegram.activate", { count: selected.length })}
            </Button>
          </div>
        )}
        <ul
          data-telegram-focus
          ref={list}
          tabIndex={-1}
          aria-label={t("telegram.channels")}
        >
          {rows.map((channel) => (
            <li
              ref={restoreTelegramFocus}
              data-telegram-focus
              tabIndex={-1}
              key={channel.id}
              className="flex flex-wrap items-center gap-x-4 gap-y-3 border-t px-4 py-3"
            >
              {picking && channel.present && (
                <Checkbox
                  aria-disabled={locked}
                  className="aria-disabled:opacity-50"
                  checked={picked.has(channel.id)}
                  aria-label={t("telegram.leave.pick", { name: channel.name })}
                  onCheckedChange={(checked) =>
                    !locked &&
                    setPicked((prev) => {
                      const next = new Set(prev);
                      if (checked) next.add(channel.id);
                      else next.delete(channel.id);
                      return next;
                    })
                  }
                />
              )}
              {!picking && canSuggest(channel) && (
                <Checkbox
                  disabled={locked}
                  checked={!excluded.has(channel.id)}
                  aria-label={t("telegram.include", { name: channel.name })}
                  onCheckedChange={(checked) =>
                    setExcluded((prev) => {
                      const next = new Set(prev);
                      if (checked) next.delete(channel.id);
                      else next.add(channel.id);
                      return next;
                    })
                  }
                />
              )}
              <Evidence
                channel={channel}
                format={format}
                connected={connected}
              />
              {connected && channel.enabled && channel.present && (
                <Button
                  size="sm"
                  variant="outline"
                  className="h-auto max-w-full whitespace-normal aria-disabled:opacity-50"
                  aria-label={t("telegram.readNow") + " · " + channel.name}
                  aria-disabled={
                    blocked || refreshDisabled || channel.history.reading
                  }
                  onClick={() => {
                    if (
                      !blocked &&
                      !refreshDisabled &&
                      !channel.history.reading
                    )
                      void run(api.historyMutation, {
                        channelId: channel.id,
                      }).then(refreshPage);
                  }}
                >
                  {t("telegram.readNow")}
                </Button>
              )}
              <Destination
                channel={channel}
                libraries={libraryMap}
                disabled={locked || !libraries}
                run={run}
              />
              <label className="flex items-center gap-2 text-sm">
                <Switch
                  aria-label={t("title.monitorAction") + " · " + channel.name}
                  checked={channel.enabled}
                  className="aria-disabled:opacity-50"
                  ref={
                    !channel.present && !channel.enabled
                      ? undefined
                      : restoreTelegramFocus
                  }
                  disabled={!channel.present && !channel.enabled}
                  aria-disabled={
                    locked || (!channel.present && !channel.enabled)
                  }
                  onCheckedChange={(enabled) =>
                    !locked &&
                    void run(api.enableMutation, { id: channel.id, enabled })
                  }
                />
                {t("title.monitorAction")}
              </label>
            </li>
          ))}
        </ul>
        {((pageNumber ?? 1) > 1 || page?.next) && (
          <div
            ref={keepListFocus}
            className="flex flex-wrap items-center justify-between gap-2 border-t px-4 py-3"
          >
            <Button
              size="sm"
              variant="outline"
              aria-disabled={blocked || !history.length}
              className="aria-disabled:opacity-50"
              onClick={(event) => {
                if (!blocked && history.length > 0)
                  navigate(event.currentTarget, history.slice(0, -1));
              }}
            >
              {t("pendingImports.prev")}
            </Button>
            <span role="status" className="text-sm">
              {t("catalogSources.pageNumber", {
                page: format(pageNumber ?? 1),
              })}
            </span>
            <Button
              size="sm"
              variant="outline"
              aria-disabled={blocked || !page?.next}
              className="aria-disabled:opacity-50"
              onClick={(event) => {
                if (!blocked && page?.next)
                  navigate(event.currentTarget, [...history, page.next]);
              }}
            >
              {t("pendingImports.next")}
            </Button>
          </div>
        )}
      </Panel>
    </div>
  );
}
