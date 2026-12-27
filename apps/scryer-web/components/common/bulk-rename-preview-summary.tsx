import { ArrowDown } from "lucide-react";
import { useTranslate } from "@/lib/context/translate-context";
import { RenamePreviewList } from "@/components/common/rename-preview-list";
import type {
  BulkRenamePlan,
  BulkRenameSummary,
} from "@/lib/hooks/use-bulk-rename";
import { sumRenameSituationCounts } from "@/lib/utils/rename-preview";
import type { TitleRecord } from "@/lib/types";

type BulkRenamePreviewSummaryProps = {
  titles: TitleRecord[];
  plansByTitleId: Record<string, BulkRenamePlan>;
  summary: BulkRenameSummary | null;
  loading: boolean;
  error: string | null;
};

export function BulkRenamePreviewSummary({
  titles,
  plansByTitleId,
  summary,
  loading,
  error,
}: BulkRenamePreviewSummaryProps) {
  const t = useTranslate();

  if (loading) {
    return (
      <p className="rounded border border-border bg-muted/40 px-3 py-2 text-xs text-muted-foreground">
        {t("rename.previewing")}
      </p>
    );
  }

  const rows = titles.flatMap((title) =>
    (plansByTitleId[title.id]?.items ?? []).map((item) => ({
      ...item,
      titleName: title.name,
    })),
  );
  const counts = sumRenameSituationCounts(
    titles.flatMap((title) => plansByTitleId[title.id]?.situationCounts ?? []),
  );

  return (
    <div className="space-y-3">
      {error ? (
        <div className="rounded border border-destructive/40 bg-destructive/10 px-3 py-2">
          <p className="text-xs text-destructive/90">{error}</p>
        </div>
      ) : null}
      {summary ? (
        <>
          <div className="max-h-64 space-y-2 overflow-auto text-xs">
            <p>
              {t("rename.organizingFolderChanges", {
                count: Object.values(plansByTitleId).reduce(
                  (count, plan) => count + (plan.organizingFolderChanges ?? 0),
                  0,
                ),
              })}
            </p>
            {titles.flatMap((title) =>
              (plansByTitleId[title.id]?.namingContext ?? []).map((context) => (
                <div
                  key={context.titleId}
                  className="break-all rounded border border-border p-2"
                >
                  <p>
                    {title.name} ·{" "}
                    {t("rename.namingLanguage", { language: context.language })}
                  </p>
                  <p className="font-[family-name:var(--font-code)]">
                    {context.currentRelativePath ?? "—"}
                  </p>
                  <ArrowDown aria-hidden className="my-1 h-3 w-3" />
                  <p className="font-[family-name:var(--font-code)]">
                    {context.proposedRelativePath}
                  </p>
                </div>
              )),
            )}
          </div>
          <div data-ui="bulk-rename-plan-summary">
            <RenamePreviewList
              rows={rows}
              counts={counts}
              dataUi="bulk-rename-plan"
            />
          </div>
        </>
      ) : null}
    </div>
  );
}
