import type { ReactNode } from "react";
import { ArrowDown, ArrowUp, Pencil, Power, Unlink2 } from "lucide-react";

import { DecisionTag } from "@/components/common/decision-tag";
import { PointerReorderHandle } from "@/components/common/pointer-reorder-handle";
import { Button } from "@/components/ui/button";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { useTranslate } from "@/lib/context/translate-context";
import type { AcquisitionSourceRow } from "@/lib/graphql/acquisition-sources";
import {
  ACQUISITION_SOURCE_TEST_TAGS,
  acquisitionSourceReasonKey,
} from "@/lib/utils/acquisition-source-error-message";
import { sourceStateTag } from "@/lib/utils/acquisition-sources";

import { formatUiDateTime } from "@/lib/utils/date-format";

const SOURCE_ORDER = "acquisition-source-order";
const KIND_LABEL = { TORZNAB: "Torznab", NEWZNAB: "Newznab" };

function Detail({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-xs text-muted-foreground">{label}</dt>
      <dd className="mt-1 space-y-1 wrap-anywhere">{children}</dd>
    </div>
  );
}

export function AcquisitionSourcesList({
  ordered,
  offset,
  first,
  pageSize,
  clients,
  busy,
  testing,
  onTest,
  onMove,
  onEdit,
  onToggle,
  onUnlink,
}: {
  ordered: AcquisitionSourceRow[];
  offset: number;
  first: number;
  pageSize: number;
  clients: ReadonlyMap<string, string>;
  busy: boolean;
  testing: ReadonlySet<string>;
  onTest: (source: AcquisitionSourceRow) => void;
  onMove: (source: AcquisitionSourceRow, targetId: string) => void;
  onEdit: (source: AcquisitionSourceRow) => void;
  onToggle: (source: AcquisitionSourceRow) => void;
  onUnlink: (source: AcquisitionSourceRow) => void;
}) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  const visible = ordered.slice(first, first + pageSize);

  return (
    <ol
      start={offset + 1}
      role="list"
      data-reorder-list={SOURCE_ORDER}
      aria-busy={busy || undefined}
      className="grid gap-2 @min-[52rem]:gap-0 @min-[52rem]:divide-y @min-[52rem]:rounded-lg @min-[52rem]:border"
    >
      {visible.map((source, index) => {
        const name = source.name ?? t("label.unknown");
        const before = ordered[index + first - 1];
        const after = ordered[index + first + 1];
        const state = sourceStateTag(source.enabled);
        const toggleLabel = t(
          source.enabled ? "label.disable" : "label.enable",
        );
        const toggleDisabled = busy || (!source.enabled && !!source.reason);
        const problemKey =
          source.reason && acquisitionSourceReasonKey(source.reason);
        const lastTest = source.lastTest;
        const testTag =
          lastTest && ACQUISITION_SOURCE_TEST_TAGS[lastTest.status];
        const testingSource = testing.has(source.id);
        const testLabel = t(
          testingSource ? "setup.testing" : "acquisitionSources.test",
        );

        return (
          <li
            key={source.id}
            data-reorder-item={source.id}
            className="grid min-w-0 gap-3 rounded-lg border bg-card p-3 text-sm @min-[52rem]:grid-cols-[minmax(9rem,1fr)_minmax(0,3fr)_auto] @min-[52rem]:items-center @min-[52rem]:rounded-none @min-[52rem]:border-0 @min-[52rem]:first:rounded-t-lg @min-[52rem]:last:rounded-b-lg"
          >
            <div className="flex min-w-0 items-start gap-2">
              {!busy && visible.length > 1 && (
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
                    {offset + index + 1}.
                  </span>
                  {name}
                </h2>
                <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                  <span className="text-xs text-muted-foreground">
                    {KIND_LABEL[source.kind]}
                  </span>
                  <DecisionTag
                    label={t(state.key)}
                    tone={state.tone}
                    symbol={state.symbol}
                  />
                </div>
              </div>
            </div>
            <dl className="grid min-w-0 grid-cols-2 gap-3 @min-[52rem]:grid-cols-3">
              <Detail label={t("acquisitionSources.limits")}>
                {source.requestLimit !== null &&
                  source.windowSeconds !== null && (
                    <div>
                      {t("acquisitionSources.budget", {
                        count: source.requestLimit,
                        seconds: source.windowSeconds,
                      })}
                    </div>
                  )}
                {source.maxInFlight !== null && (
                  <div>
                    {t("acquisitionSources.concurrent", {
                      count: source.maxInFlight,
                    })}
                  </div>
                )}
                {source.requestLimit === null &&
                  source.maxInFlight === null &&
                  t("lists.detail.noCap")}
              </Detail>
              <Detail label={t("settings.indexerDownloadClient")}>
                {source.downloadClientId
                  ? (clients.get(source.downloadClientId) ?? t("label.unknown"))
                  : t("label.none")}
              </Detail>
              <Detail label={t("acquisitionSources.lastTest")}>
                {lastTest && testTag ? (
                  <>
                    <DecisionTag
                      label={t(testTag.key)}
                      tone={testTag.tone}
                      symbol={testTag.symbol}
                    />
                    <div>
                      <time dateTime={lastTest.testedAt}>
                        {formatUiDateTime(lastTest.testedAt, dateTimeFormat, {
                          fallback: lastTest.testedAt,
                        })}
                      </time>
                    </div>
                  </>
                ) : (
                  t("acquisitionSources.untested")
                )}
              </Detail>
              {source.reason && (
                <div className="col-span-full min-w-0">
                  <dt className="sr-only">{t("acquisitionSources.problem")}</dt>
                  <dd className="wrap-anywhere text-xs">
                    <DecisionTag
                      label={t("acquisitionSources.problem")}
                      tone="warning"
                      symbol="alert"
                    />
                    <span className="ms-2">
                      {problemKey ? t(problemKey) : source.reason}
                    </span>
                  </dd>
                </div>
              )}
            </dl>
            <div
              role="group"
              aria-label={`${name} · ${t("label.actions")}`}
              className="flex flex-wrap items-center gap-1"
            >
              <Button
                type="button"
                variant="outline"
                size="sm"
                aria-label={`${testLabel} · ${name}`}
                aria-busy={testingSource || undefined}
                aria-disabled={busy || testingSource}
                className="aria-disabled:opacity-50"
                onClick={() => {
                  if (!busy && !testingSource) onTest(source);
                }}
              >
                {testLabel}
              </Button>
              <Button
                variant="ghost"
                size="icon"
                aria-disabled={busy || !before}
                className="aria-disabled:opacity-50"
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
                variant="ghost"
                size="icon"
                aria-disabled={busy || !after}
                className="aria-disabled:opacity-50"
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
              <Button
                variant="outline"
                size="icon"
                title={toggleLabel}
                aria-label={`${toggleLabel} · ${name}`}
                aria-disabled={toggleDisabled}
                className="aria-disabled:opacity-50"
                onClick={() => {
                  if (!toggleDisabled) onToggle(source);
                }}
              >
                <Power aria-hidden="true" />
              </Button>
              <Button
                variant="ghost"
                size="icon"
                title={t("label.edit")}
                aria-label={`${t("label.edit")} · ${name}`}
                aria-disabled={busy}
                className="aria-disabled:opacity-50"
                onClick={() => {
                  if (!busy) onEdit(source);
                }}
              >
                <Pencil aria-hidden="true" />
              </Button>
              <Button
                variant="ghost"
                size="icon"
                title={t("acquisitionSources.unlink")}
                aria-label={`${t("acquisitionSources.unlink")} · ${name}`}
                aria-disabled={busy}
                className="aria-disabled:opacity-50"
                onClick={() => {
                  if (!busy) onUnlink(source);
                }}
              >
                <Unlink2 aria-hidden="true" />
              </Button>
            </div>
          </li>
        );
      })}
    </ol>
  );
}
