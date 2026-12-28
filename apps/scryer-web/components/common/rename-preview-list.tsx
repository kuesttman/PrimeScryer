import { useId, useState } from "react";
import { ArrowDown } from "lucide-react";

import { DecisionCodeTag, DecisionTag } from "@/components/common/decision-tag";
import { useTranslate } from "@/lib/context/translate-context";
import { ERROR_REASON_KEYS } from "@/lib/graphql/error-message";
import {
  compareRenamePaths,
  filterRenamePreview,
  type RenamePreviewItem,
  type RenameSituationCount,
} from "@/lib/utils/rename-preview";

const REASON_KEYS: Readonly<Record<string, string>> = {
  collision_within_plan: "rename.reason.sameTarget",
  collision_existing_tracked: "rename.reason.occupied",
  collision_with_other_episode: "rename.reason.otherEpisode",
  no_source_path: "rename.reason.sourceUnknown",
  missing_metadata: "rename.reason.metadata",
  title_outside_library_roots: "rename.reason.outsideRoots",
  cross_root_rename_refused: "error.reason.LIBRARY_RENAME_PATH_OUTSIDE_ROOT",
  invalid_title_folder_template: "rename.reason.folderTemplate",
  LIBRARY_RENAME_LATIN_NAME_REQUIRED: "rename.reason.latinTitleRequired",
  MOVIE_PLACEMENT_SOURCE_OUTSIDE_RECORDED_FOLDER: "rename.reason.outsideFolder",
  MOVIE_PLACEMENT_MAJORITY_OUTSIDE_RECORDED_FOLDER:
    "rename.reason.mostOutsideFolder",
  quality_profile_names_unavailable:
    "rename.blocked.qualityProfileNamesUnavailable",
};

function PathParts({
  parts,
}: {
  parts: ReturnType<typeof compareRenamePaths>["current"];
}) {
  return parts.map(({ prefix, change, suffix }, index) => (
    <span key={index}>
      {prefix}
      {change ? (
        <strong className="rounded-sm bg-muted text-foreground">
          {change}
        </strong>
      ) : null}
      {suffix}
    </span>
  ));
}

function RenamePathComparison({
  current,
  proposed,
  dataUi,
}: {
  current: string;
  proposed: string | null;
  dataUi: string;
}) {
  const t = useTranslate();
  const changes =
    proposed && proposed !== current
      ? compareRenamePaths(current, proposed)
      : null;

  return (
    <div className="font-[family-name:var(--font-code)] text-xs text-muted-foreground">
      <span className="sr-only">{t("rename.currentPath")}</span>
      <div
        data-ui={`${dataUi}-current-path`}
        className="wrap-anywhere"
        dir="auto"
      >
        {changes && current ? (
          <PathParts parts={changes.current} />
        ) : (
          current || "—"
        )}
      </div>
      {changes ? (
        <>
          <ArrowDown
            aria-hidden
            className="my-1 size-3.5 text-[var(--scry-accent-text)]"
          />
          <span className="sr-only">{t("rename.proposedPath")}</span>
          <div
            data-ui={`${dataUi}-proposed-path`}
            className="wrap-anywhere"
            dir="auto"
          >
            <PathParts parts={changes.proposed} />
          </div>
        </>
      ) : null}
    </div>
  );
}

function formatBitrate(bps: number | string | null): string | null {
  const value = Number(bps);
  if (!Number.isFinite(value) || value <= 0) return null;
  const mbps = value >= 1_000_000;
  return `${(value / (mbps ? 1_000_000 : 1_000)).toLocaleString(undefined, { maximumFractionDigits: mbps ? 1 : 0 })} ${mbps ? "Mbps" : "kbps"}`;
}

type RenamePreviewRow = RenamePreviewItem & {
  titleName?: string;
};

export function RenamePreviewList({
  rows,
  counts,
  dataUi,
}: {
  rows: readonly RenamePreviewRow[];
  counts: readonly RenameSituationCount[];
  dataUi: string;
}) {
  const t = useTranslate();
  const listId = useId();
  const [filter, setFilter] = useState<string | null>(null);
  const activeFilter = counts.some(({ situation }) => situation === filter)
    ? filter
    : null;
  const items = filterRenamePreview(rows, activeFilter);
  const total = counts.reduce(
    (count, entry) =>
      count +
      (activeFilter === null || entry.situation === activeFilter
        ? entry.count
        : 0),
    0,
  );

  const filters = [
    {
      situation: null,
      count: counts.reduce((count, entry) => count + entry.count, 0),
    },
    ...counts,
  ];

  return (
    <div className="min-w-0 space-y-2">
      {counts.length > 0 ? (
        <div
          role="group"
          aria-label={t("rename.filterSituation")}
          className="flex flex-wrap gap-1.5"
        >
          {filters.map(({ situation, count }) => (
            <button
              key={situation === null ? "all" : `situation:${situation}`}
              type="button"
              aria-controls={listId}
              aria-pressed={activeFilter === situation}
              onClick={() => setFilter(situation)}
              className="inline-flex min-h-8 max-w-full items-center rounded-md p-0.5 hover:bg-muted aria-pressed:bg-accent aria-pressed:ring-1 aria-pressed:ring-ring focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
            >
              {situation === null ? (
                <DecisionTag
                  label={t("label.all")}
                  symbol="file"
                  count={count}
                />
              ) : (
                <DecisionCodeTag code={situation} count={count} />
              )}
            </button>
          ))}
        </div>
      ) : null}
      <p
        role="status"
        className={
          items.length < total ? "text-xs text-muted-foreground" : "sr-only"
        }
      >
        {t("rename.shownFiles", { shown: items.length, total })}
      </p>
      {counts.length === 0 ? (
        <p className="text-xs text-muted-foreground">
          {t("rename.noRenamableFiles")}
        </p>
      ) : null}
      <div
        id={listId}
        className={
          items.length
            ? "max-h-96 overflow-auto rounded-lg border border-border"
            : undefined
        }
      >
        {items.length > 0 ? (
          <ul>
            {items.map((item, index) => {
              const { facts, reasonCode, situation } = item;
              const reasonKey = Object.hasOwn(REASON_KEYS, reasonCode)
                ? REASON_KEYS[reasonCode]
                : ERROR_REASON_KEYS[reasonCode];
              const issue =
                situation === "BLOCKED" || situation === "COLLISION";
              const bitrate = formatBitrate(facts?.bitrateBps ?? null);
              return (
                <li
                  key={`${item.currentPath}-${index}`}
                  className="min-w-0 space-y-2 border-t border-border px-3 py-2 first:border-t-0"
                >
                  {item.titleName ? (
                    <p className="wrap-anywhere text-xs font-semibold">
                      {item.titleName}
                    </p>
                  ) : null}
                  <div className="flex flex-wrap gap-1">
                    <DecisionCodeTag code={situation} />
                    {facts ? <DecisionCodeTag code={facts.audio} /> : null}
                    {facts?.resolution ? (
                      <DecisionTag label={facts.resolution} symbol="screen" />
                    ) : null}
                    {facts?.dynamicRange ? (
                      <DecisionTag label={facts.dynamicRange} symbol="sun" />
                    ) : null}
                    {facts?.videoCodec ? (
                      <DecisionTag label={facts.videoCodec} symbol="film" />
                    ) : null}
                    {bitrate ? (
                      <DecisionTag label={bitrate} symbol="bolt" />
                    ) : null}
                  </div>
                  <RenamePathComparison
                    dataUi={dataUi}
                    current={item.currentPath}
                    proposed={
                      situation === "UNCHANGED" ? null : item.proposedPath
                    }
                  />
                  {issue && reasonCode ? (
                    <p
                      data-ui={`${dataUi}-blocked-reason`}
                      className="wrap-anywhere text-xs text-[var(--scry-warning-text)]"
                    >
                      {typeof reasonKey === "string"
                        ? t(reasonKey)
                        : reasonCode}
                    </p>
                  ) : null}
                </li>
              );
            })}
          </ul>
        ) : null}
      </div>
    </div>
  );
}
