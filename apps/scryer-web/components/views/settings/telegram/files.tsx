import { useEffect, useRef, useState } from "react";
import type { Client } from "@urql/core";
import {
  ArrowUpCircle,
  CheckCircle2,
  ChevronDown,
  CircleHelp,
  CircleMinus,
  CirclePlus,
  Files,
  Search,
  Split,
} from "lucide-react";
import { Panel } from "@/components/common/panel";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  SingleSelectField,
  selectTriggerClassName,
} from "@/components/ui/select";
import { useTranslate } from "@/lib/context/translate-context";
import { facetById } from "@/lib/facets/registry";
import { useFacets } from "@/lib/facets/use-facets";
import {
  CHANNEL_OPTION_PAGE_SIZE,
  FILE_PAGE_SIZE,
  useChannelOptions,
  useTelegramFiles,
} from "@/lib/hooks/use-telegram";
import { formatByteCount } from "@/lib/utils/byte-size";
import {
  identificationKeys,
  pagedSearchTerm,
  restoreTelegramFocus,
  type ChannelOption,
  type FileCounts,
  type Situation,
  type TelegramFile,
} from "@/lib/utils/telegram";

type Props = {
  client: Client;
  visible: boolean;
  format: (value: number) => string;
};

const situations = {
  MISSING: {
    count: "missing",
    label: "telegram.missing",
    tone: "accent",
    icon: CirclePlus,
  },
  BETTER: {
    count: "better",
    label: "catalogComparison.verdictVersionDiffers",
    tone: "info",
    icon: ArrowUpCircle,
  },
  OWNED: {
    count: "owned",
    label: "catalogComparison.verdictOwned",
    tone: "positive",
    icon: CheckCircle2,
  },
  UNKNOWN: {
    count: "unknown",
    label: "telegram.unidentified",
    tone: "neutral",
    icon: CircleHelp,
  },
  AMBIGUOUS: {
    count: "ambiguous",
    label: "telegram.ambiguous",
    tone: "warning",
    icon: Split,
  },
  INCOMPLETE: {
    count: "incomplete",
    label: "telegram.incomplete",
    tone: "warning",
    icon: Files,
  },
  DELETED: {
    count: "deleted",
    label: "history.fileDeleted",
    tone: "neutral",
    icon: CircleMinus,
  },
} as const satisfies Record<
  Situation,
  {
    count: keyof FileCounts;
    label: string;
    tone: string;
    icon: typeof CirclePlus;
  }
>;
const choices = Object.keys(situations) as Situation[];

function usePagedSearch(scope: "channels" | "files") {
  const [value, setValue] = useState("");
  const [search, setSearch] = useState<string>();
  const [offset, setOffset] = useState(0);
  const term = pagedSearchTerm(value, scope);
  useEffect(() => {
    if (term === search) return;
    const timer = setTimeout(() => {
      setSearch(term);
      setOffset(0);
    }, 300);
    return () => clearTimeout(timer);
  }, [term, search]);
  return { value, setValue, search, offset, setOffset };
}

function PageButtons({
  offset,
  size,
  next,
  change,
  format,
}: {
  offset: number;
  size: number;
  next: boolean;
  change: (value: number) => void;
  format: Props["format"];
}) {
  const t = useTranslate();
  if (!offset && !next) return null;
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 border-t py-3">
      <Button
        variant="outline"
        size="sm"
        disabled={!offset}
        onClick={() => change(offset - size)}
      >
        {t("pendingImports.prev")}
      </Button>
      <span role="status" className="text-sm">
        {t("catalogSources.pageNumber", { page: format(offset / size + 1) })}
      </span>
      <Button
        variant="outline"
        size="sm"
        disabled={!next}
        onClick={() => change(offset + size)}
      >
        {t("pendingImports.next")}
      </Button>
    </div>
  );
}

function ReadError({ error, retry }: { error: string; retry: () => void }) {
  const t = useTranslate();
  return (
    <div
      role="alert"
      className="flex flex-wrap items-center gap-2 text-sm text-[var(--scry-danger-text)]"
    >
      {t(error)}
      <Button
        ref={restoreTelegramFocus}
        variant="outline"
        size="sm"
        onClick={retry}
      >
        {t("label.retry")}
      </Button>
    </div>
  );
}

function ChannelPicker({
  client,
  visible,
  format,
  selected,
  onSelect,
}: Props & {
  selected?: ChannelOption;
  onSelect: (value?: ChannelOption) => void;
}) {
  const t = useTranslate();
  const [open, setOpen] = useState(false);
  const { value, setValue, search, offset, setOffset } =
    usePagedSearch("channels");
  const options = useChannelOptions(client, visible && open, search, offset);
  const select = (channel?: ChannelOption) => {
    onSelect(channel);
    setOpen(false);
  };
  return (
    <div className="flex min-w-0 flex-1 basis-52 flex-col gap-1.5">
      <label
        className="text-sm font-medium text-[var(--scry-ink2)]"
        htmlFor="tg-files-channel"
      >
        {t("telegram.channels")}
      </label>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          id="tg-files-channel"
          className={selectTriggerClassName({ className: "w-full" })}
        >
          <bdi className="truncate">{selected?.name ?? t("label.all")}</bdi>
          <ChevronDown aria-hidden />
        </PopoverTrigger>
        <PopoverContent
          align="start"
          aria-label={t("telegram.channels")}
          className="max-h-[var(--radix-popover-content-available-height)] max-w-[calc(100vw-2rem)] space-y-2 overflow-y-auto p-3"
        >
          <Input
            type="search"
            value={value}
            maxLength={128}
            placeholder={t("telegram.search")}
            aria-label={t("telegram.search")}
            onChange={(e) => setValue(e.target.value)}
          />
          <Button
            size="sm"
            variant="ghost"
            aria-pressed={!selected}
            onClick={() => select()}
          >
            {t("label.all")}
          </Button>
          {options.error ? (
            <ReadError error={options.error} retry={options.retry} />
          ) : !options.data?.length ? (
            <p role="status" className="text-sm text-muted-foreground">
              {t(options.data ? "status.nothingFound" : "label.loading")}
            </p>
          ) : (
            <div key={offset} className="max-h-52 overflow-y-auto">
              {options.data
                .slice(0, CHANNEL_OPTION_PAGE_SIZE)
                .map((channel) => (
                  <Button
                    key={channel.id}
                    className="h-auto w-full justify-start whitespace-normal py-2 text-start [overflow-wrap:anywhere] aria-pressed:bg-muted"
                    size="sm"
                    variant="ghost"
                    aria-pressed={selected?.id === channel.id}
                    onClick={() => select(channel)}
                  >
                    <bdi>{channel.name}</bdi>
                  </Button>
                ))}
            </div>
          )}
          <PageButtons
            offset={offset}
            size={CHANNEL_OPTION_PAGE_SIZE}
            next={(options.data?.length ?? 0) > CHANNEL_OPTION_PAGE_SIZE}
            change={setOffset}
            format={format}
          />
        </PopoverContent>
      </Popover>
    </div>
  );
}

function FileRow({
  file,
  format,
}: {
  file: TelegramFile;
  format: Props["format"];
}) {
  const t = useTranslate();
  const {
    icon: Icon,
    label,
    tone,
  } = situations[file.situation] ?? situations.UNKNOWN;
  const source =
    file.identificationSource && identificationKeys[file.identificationSource];
  const title =
    file.matchedTitle || file.title || file.name || t("label.unknown");
  return (
    <li className="flex flex-wrap items-center gap-x-4 gap-y-2 border-t px-4 py-3 text-sm">
      <div className="min-w-0 flex-1 basis-64 space-y-1">
        <div className="flex flex-wrap items-center gap-2">
          <bdi className="font-medium">
            {title}
            {file.year != null && " (" + file.year + ")"}
          </bdi>
          {file.season != null && (
            <span>{t("title.seasonNumber", { number: file.season })}</span>
          )}
          {file.episode != null && (
            <span>{t("calendar.episode", { episode: file.episode })}</span>
          )}
          <Badge tone="outline">
            {t(
              facetById(file.kind)?.searchLabelKey ??
                "catalogComparison.kindUnknown",
            )}
          </Badge>
        </div>
        {file.name && file.name !== title && (
          <bdi className="block text-xs text-muted-foreground">{file.name}</bdi>
        )}
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
          <bdi>{file.channelName}</bdi>
          {source && <span>{t(source)}</span>}
          <span>{formatByteCount(file.totalSize)}</span>
          <span>
            {t("telegram.parts")} · {format(file.parts)}
          </span>
          {file.resolution && <Badge tone="outline">{file.resolution}</Badge>}
        </div>
      </div>
      <Badge tone={tone} className="max-w-full gap-1.5 whitespace-normal">
        <Icon aria-hidden />
        {t(label)}
      </Badge>
    </li>
  );
}

export function TelegramFiles({ client, visible, format }: Props) {
  const t = useTranslate();
  const { facets, isVisible } = useFacets();
  const [channel, setChannel] = useState<ChannelOption>();
  const [situation, setSituation] = useState<Situation>();
  const [kind, setKind] = useState<string>();
  const { value, setValue, search, offset, setOffset } =
    usePagedSearch("files");
  const list = useRef<HTMLUListElement>(null);
  const activeKind = isVisible(kind) ? kind : undefined;
  const { counts, rows } = useTelegramFiles(
    client,
    visible,
    { channelId: channel?.id, situation, kind: activeKind, search },
    offset,
  );
  const totals = counts.data;
  const total =
    totals &&
    (situation
      ? totals[situations[situation].count]
      : choices.reduce((n, choice) => n + totals[situations[choice].count], 0));
  const error = rows.error ?? counts.error;
  const refresh = () => {
    rows.retry();
    counts.retry();
  };
  return (
    <Panel
      flush
      title={t("telegram.files")}
      data-telegram-focus
      tabIndex={-1}
      aria-label={t("telegram.files")}
      actions={
        <Button size="sm" variant="outline" onClick={refresh}>
          {t("label.refresh")}
        </Button>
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
            className="ps-9"
            value={value}
            maxLength={128}
            aria-label={t("label.search")}
            placeholder={t("label.search")}
            onChange={(e) => setValue(e.target.value)}
          />
        </div>
        <ChannelPicker
          client={client}
          visible={visible}
          format={format}
          selected={channel}
          onSelect={(choice) => {
            setChannel(choice);
            setOffset(0);
          }}
        />
        <SingleSelectField
          id="tg-files-kind"
          className="flex-1 basis-36"
          label={t("label.type")}
          value={activeKind ?? "all"}
          options={[
            { value: "all", label: t("label.all") },
            ...facets.map((f) => ({ value: f.id, label: t(f.searchLabelKey) })),
            { value: "UNKNOWN", label: t("catalogComparison.kindUnknown") },
          ]}
          onValueChange={(v) => {
            setKind(v === "all" ? undefined : v);
            setOffset(0);
          }}
        />
      </div>
      <div
        role="group"
        aria-label={t("label.status")}
        className="flex flex-wrap gap-2 px-4 pb-3"
      >
        {[undefined, ...choices].map((choice) => {
          const meta = choice && situations[choice];
          const amount = meta ? counts.data?.[meta.count] : undefined;
          return (
            <Button
              key={choice ?? "all"}
              variant={situation === choice ? "default" : "outline"}
              size="sm"
              className="h-auto max-w-full whitespace-normal py-1.5 tabular-nums"
              aria-pressed={situation === choice}
              onClick={() => {
                setSituation(choice);
                setOffset(0);
              }}
            >
              {t(meta?.label ?? "label.all")}
              {meta && " · " + (amount == null ? "—" : format(amount))}
            </Button>
          );
        })}
      </div>
      {error && (
        <div className="px-4 pb-3">
          <ReadError
            error={error}
            retry={() => {
              if (rows.error) rows.retry();
              if (counts.error) counts.retry();
            }}
          />
        </div>
      )}
      {!rows.error && !rows.data?.length && (
        <p role="status" className="border-t p-4 text-sm text-muted-foreground">
          {t(rows.data ? "status.nothingFound" : "label.loading")}
        </p>
      )}
      <ul
        ref={list}
        tabIndex={-1}
        aria-label={t("telegram.files")}
        aria-busy={!rows.error && !rows.data}
        className="scroll-mt-4"
      >
        {rows.data?.map((file) => (
          <FileRow
            key={file.channelId + "/" + file.messageId}
            file={file}
            format={format}
          />
        ))}
      </ul>
      <div className="px-4">
        <PageButtons
          offset={offset}
          size={FILE_PAGE_SIZE}
          format={format}
          next={
            rows.data?.length === FILE_PAGE_SIZE &&
            (total == null || total > offset + FILE_PAGE_SIZE)
          }
          change={(next) => {
            setOffset(next);
            list.current?.focus({ preventScroll: true });
            list.current?.scrollIntoView({ block: "start" });
          }}
        />
      </div>
    </Panel>
  );
}
