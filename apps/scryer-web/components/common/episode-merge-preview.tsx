import type { ReactNode } from "react";

import { DecisionCodeTag, DecisionTag } from "@/components/common/decision-tag";
import { useTranslate } from "@/lib/context/translate-context";
import {
  episodeMergeRefusalKey,
  type buildEpisodeMergePreview,
} from "@/lib/utils/episode-merge";

const ROW_CLASS =
  "min-w-0 space-y-1 border-t border-border px-3 py-2 first:border-t-0";

function MergeChangeList({
  label,
  count,
  shown,
  children,
}: {
  label: string;
  count: number;
  shown: number;
  children: ReactNode;
}) {
  const t = useTranslate();
  return (
    <section className="min-w-0 space-y-1.5">
      <h3 className="flex flex-wrap items-baseline gap-x-2 text-sm font-semibold">
        {label}
        <span className="text-xs font-normal tabular-nums text-muted-foreground">
          {shown < count
            ? t("move.groupShowing", { shown, total: count })
            : count.toLocaleString()}
        </span>
      </h3>
      <ul className="rounded-lg border border-border">{children}</ul>
    </section>
  );
}

export function EpisodeMergeDirection({
  id,
  before,
  after,
}: {
  id?: string;
  before: string;
  after: string;
}) {
  const t = useTranslate();
  return (
    <div
      id={id}
      className="flex flex-wrap items-baseline gap-x-2 gap-y-1 text-xs tabular-nums"
    >
      <span dir="auto" className="wrap-anywhere text-muted-foreground">
        {t("episodeMerge.before", { value: before })}
      </span>
      {/* The arrow wraps with what it points to, never alone at a line end. */}
      <span className="flex min-w-0 items-baseline gap-x-2">
        <span className="text-muted-foreground" aria-hidden>
          →
        </span>
        <strong dir="auto" className="wrap-anywhere font-medium">
          {t("episodeMerge.after", { value: after })}
        </strong>
      </span>
    </div>
  );
}

function EpisodeMergeRefusalTag({
  reason,
  count,
}: {
  reason: string;
  count?: number;
}) {
  const t = useTranslate();
  const key = episodeMergeRefusalKey(reason);
  return (
    <DecisionTag
      // The same sentence serves as an error message; a tag drops its period.
      label={key ? t(key).replace(/[.。]$/u, "") : reason}
      tone="warning"
      symbol="alert"
      count={count}
    />
  );
}

function fileLinkLabel(
  episode: string,
  role: string,
  t: ReturnType<typeof useTranslate>,
) {
  const roleLabel =
    role === "primary"
      ? t("mediaFile.primary")
      : role === "additional"
        ? t("mediaFile.additional")
        : role;
  return `${episode} · ${roleLabel}`;
}

export function EpisodeMergePreviewList({
  preview,
}: {
  preview: ReturnType<typeof buildEpisodeMergePreview>;
}) {
  const t = useTranslate();
  if (preview.totalPairs === 0) {
    return (
      <p className="text-sm text-muted-foreground">
        {t("episodeMerge.noPairs")}
      </p>
    );
  }

  return (
    <div className="min-w-0 space-y-4">
      <div className="flex flex-wrap gap-1.5">
        <DecisionCodeTag
          code="EPISODE_MERGE_FOLD"
          count={preview.pairsToMerge}
        />
        {preview.pairsRefused > 0 ? (
          <DecisionCodeTag code="BLOCKED" count={preview.pairsRefused} />
        ) : null}
        {preview.refusals.map(({ reason, pairs }) => (
          <EpisodeMergeRefusalTag key={reason} reason={reason} count={pairs} />
        ))}
      </div>

      <MergeChangeList
        label={t("episodeMerge.pairs")}
        count={preview.totalPairs}
        shown={preview.pairRows.length}
      >
        {preview.pairRows.map(({ id, before, after, refusal }) => (
          <li key={id} className={ROW_CLASS}>
            {refusal === null ? (
              <EpisodeMergeDirection before={before} after={after} />
            ) : (
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                <p
                  dir="auto"
                  className="wrap-anywhere text-xs tabular-nums text-muted-foreground"
                >
                  {before} / {after}
                </p>
                <EpisodeMergeRefusalTag reason={refusal} />
              </div>
            )}
          </li>
        ))}
      </MergeChangeList>

      {preview.fileRows.length > 0 ? (
        <MergeChangeList
          label={t("episodeMerge.fileChanges")}
          count={preview.totalFileChanges}
          shown={preview.fileRows.length}
        >
          {preview.fileRows.map((link) => (
            <li
              key={JSON.stringify([
                link.fileId,
                link.fromEpisodeId,
                link.intoEpisodeId,
              ])}
              className={ROW_CLASS}
            >
              <p dir="auto" className="wrap-anywhere font-mono text-xs">
                {link.filePath}
              </p>
              <EpisodeMergeDirection
                before={fileLinkLabel(link.before, link.roleBefore, t)}
                after={fileLinkLabel(link.after, link.roleAfter, t)}
              />
            </li>
          ))}
        </MergeChangeList>
      ) : null}

      {preview.renumberedRows.length > 0 ? (
        <MergeChangeList
          label={t("episodeMerge.renumbered")}
          count={preview.totalRenumbered}
          shown={preview.renumberedRows.length}
        >
          {preview.renumberedRows.map(({ id, before, after }) => (
            <li key={id} className={ROW_CLASS}>
              <EpisodeMergeDirection before={before} after={after} />
            </li>
          ))}
        </MergeChangeList>
      ) : null}

      {preview.emptiedSeasons.length > 0 ? (
        <MergeChangeList
          label={t("episodeMerge.emptySeasons")}
          count={preview.totalEmptiedSeasons}
          shown={preview.emptiedSeasons.length}
        >
          {preview.emptiedSeasons.map(({ collectionId, seasonNumber }) => (
            <li key={collectionId} className={ROW_CLASS}>
              <DecisionTag
                label={t("title.seasonNumber", { number: seasonNumber })}
                tone="warning"
                symbol="folder"
              />
            </li>
          ))}
        </MergeChangeList>
      ) : null}
    </div>
  );
}
