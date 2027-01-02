import { ArrowDown, ArrowRight, ArrowUp } from "lucide-react";
import { Link } from "react-router";

import { DecisionTag } from "@/components/common/decision-tag";
import { PointerReorderHandle } from "@/components/common/pointer-reorder-handle";
import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import type { ListedSource } from "@/lib/graphql/source-list";
import { sourceStateTag } from "@/lib/utils/acquisition-sources";
import { formatUiDateTime } from "@/lib/utils/date-format";
import { buildViewPath } from "@/lib/utils/routing";
import {
  LISTED_SOURCE_KINDS,
  listedSourceHintKey,
  listedSourceName,
  listedSourceTag,
} from "@/lib/utils/source-list";

const SOURCE_ORDER = "unified-source-order";
const OPEN_CLASS = "h-auto min-h-9 whitespace-normal max-sm:min-h-11";
const ARROW_CLASS = "max-sm:size-11 aria-disabled:opacity-50";

export function SourceList({
  sources,
  busy,
  onMove,
  onEditProgram,
}: {
  sources: ListedSource[];
  busy: boolean;
  onMove: (source: ListedSource, targetId: string) => void;
  onEditProgram: (source: ListedSource) => void;
}) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  return (
    <ol
      role="list"
      aria-label={t("sourceList.all")}
      aria-busy={busy || undefined}
      data-reorder-list={SOURCE_ORDER}
      className="grid gap-2 @min-[46rem]:gap-0 @min-[46rem]:rounded-lg @min-[46rem]:border"
    >
      {sources.map((source, index) => {
        const name = listedSourceName(source, t);
        const kind = LISTED_SOURCE_KINDS[source.kind];
        const before = sources[index - 1];
        const after = sources[index + 1];
        const enabled = sourceStateTag(source.enabled);
        const state = listedSourceTag(source);
        const hint = listedSourceHintKey(source);
        const openContent = (
          <>
            {t("sourceList.open")}
            <span className="sr-only">: {name}</span>
            <ArrowRight aria-hidden="true" className="rtl:rotate-180" />
          </>
        );
        return (
          <li
            key={source.id}
            data-reorder-item={source.id}
            className="grid min-w-0 gap-3 rounded-lg border bg-card p-3 text-sm @min-[46rem]:grid-cols-[minmax(0,1fr)_auto] @min-[46rem]:items-center @min-[46rem]:rounded-none @min-[46rem]:border-x-0 @min-[46rem]:border-t-0 @min-[46rem]:first:rounded-t-lg @min-[46rem]:last:rounded-b-lg @min-[46rem]:last:border-b-0"
          >
            <div className="flex min-w-0 items-start gap-2">
              {sources.length > 1 && (
                <PointerReorderHandle
                  title={t("qualityProfile.decisionStepDrag", { value: name })}
                  onDrop={(target) => {
                    if (target.list === SOURCE_ORDER && target.item)
                      onMove(source, target.item);
                  }}
                />
              )}
              <div className="min-w-0 space-y-1.5">
                <h2 className="font-medium wrap-anywhere">
                  <span className="me-1.5 text-muted-foreground tabular-nums">
                    {index + 1}.
                  </span>
                  {name}
                </h2>
                <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                  {source.name !== null && (
                    <span className="text-xs text-muted-foreground">
                      {t(kind.key)}
                    </span>
                  )}
                  <DecisionTag
                    label={t(enabled.key)}
                    tone={enabled.tone}
                    symbol={enabled.symbol}
                  />
                  {state && (
                    <DecisionTag
                      label={t(
                        state.key,
                        state.count === undefined
                          ? undefined
                          : { count: state.count },
                      )}
                      tone={state.tone}
                      symbol={state.symbol}
                    />
                  )}
                  {source.validUntil && (
                    <span className="text-xs text-muted-foreground">
                      {t("catalogSources.accounts.validUntil", {
                        date: formatUiDateTime(
                          source.validUntil,
                          dateTimeFormat,
                          { fallback: source.validUntil },
                        ),
                      })}
                    </span>
                  )}
                </div>
                {hint && (
                  <p className="text-xs text-muted-foreground">{t(hint)}</p>
                )}
              </div>
            </div>
            <div
              role="group"
              aria-label={`${name} · ${t("label.actions")}`}
              className="flex flex-wrap items-center gap-1"
            >
              <Button
                type="button"
                variant="ghost"
                size="icon"
                aria-disabled={busy || !before}
                className={ARROW_CLASS}
                aria-label={t("qualityProfile.decisionStepMoveUp", {
                  value: name,
                })}
                title={t("label.moveUp")}
                onClick={() => {
                  if (!busy && before) onMove(source, before.id);
                }}
              >
                <ArrowUp aria-hidden="true" />
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                aria-disabled={busy || !after}
                className={ARROW_CLASS}
                aria-label={t("qualityProfile.decisionStepMoveDown", {
                  value: name,
                })}
                title={t("label.moveDown")}
                onClick={() => {
                  if (!busy && after) onMove(source, after.id);
                }}
              >
                <ArrowDown aria-hidden="true" />
              </Button>
              {kind.section ? (
                <Button
                  asChild
                  variant="outline"
                  size="sm"
                  className={OPEN_CLASS}
                >
                  <Link to={buildViewPath("settings", kind.section)}>
                    {openContent}
                  </Link>
                </Button>
              ) : (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  aria-disabled={busy}
                  className={`${OPEN_CLASS} aria-disabled:opacity-50`}
                  onClick={() => {
                    if (!busy) onEditProgram(source);
                  }}
                >
                  {openContent}
                </Button>
              )}
            </div>
          </li>
        );
      })}
    </ol>
  );
}
