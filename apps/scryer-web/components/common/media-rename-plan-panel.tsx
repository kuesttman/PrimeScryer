import { ArrowDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import { RenamePreviewList } from "@/components/common/rename-preview-list";
import type {
  RenamePreviewItem,
  RenameSituationCount,
} from "@/lib/utils/rename-preview";

export type MediaRenamePlanView = {
  fingerprint: string;
  total: number;
  organizingFolderChanges?: number;
  namingContext?: {
    titleId: string;
    language: string;
    currentRelativePath: string | null;
    proposedRelativePath: string;
    organizingFolderChanged?: boolean;
  }[];
  items: RenamePreviewItem[];
  situationCounts: RenameSituationCount[];
};

export type MediaRenamePlan = MediaRenamePlanView & {
  titleId?: string | null;
  renamable: number;
  folderRepairs?: number;
};

/**
 * Whether applying a plan would change anything: a file to rename, or a
 * title whose folder record is repaired although none of its files move.
 */
export function renamePlanHasWork(plan: {
  renamable: number;
  folderRepairs?: number;
}): boolean {
  return plan.renamable > 0 || (plan.folderRepairs ?? 0) > 0;
}

/** What a rename would change: the summary and each file's old and new path. */
export function MediaRenamePlanDetails({
  plan,
  changesOnly = false,
}: {
  plan: MediaRenamePlanView;
  /** Leaves out files and folders the rename would not touch. */
  changesOnly?: boolean;
}) {
  const t = useTranslate();
  const items = changesOnly
    ? plan.items.filter((item) => item.situation !== "UNCHANGED")
    : plan.items;
  const namingContext = changesOnly
    ? plan.namingContext?.filter((context) => context.organizingFolderChanged)
    : plan.namingContext;

  return (
    <div className="space-y-3">
      {namingContext?.length ? (
        <div className="space-y-2 rounded-lg border border-border p-3 text-sm">
          <p>
            {t("rename.organizingFolderChanges", {
              count: plan.organizingFolderChanges ?? 0,
            })}
          </p>
          {namingContext.map((context) => (
            <div key={context.titleId} className="break-all">
              <p className="text-muted-foreground">
                {t("rename.namingLanguage", { language: context.language })}
              </p>
              <p className="font-[family-name:var(--font-code)] text-xs">
                {context.currentRelativePath ?? "—"}
              </p>
              <ArrowDown aria-hidden className="my-1 h-3 w-3" />
              <p className="font-[family-name:var(--font-code)] text-xs">
                {context.proposedRelativePath}
              </p>
            </div>
          ))}
        </div>
      ) : null}
      <RenamePreviewList
        key={plan.fingerprint}
        rows={items}
        counts={
          changesOnly
            ? plan.situationCounts.filter(
                ({ situation }) => situation !== "UNCHANGED",
              )
            : plan.situationCounts
        }
        dataUi="media-rename-plan"
      />
    </div>
  );
}

export function MediaRenamePlanPanel({
  plan,
  applying,
  applyDisabled,
  onApply,
  onCancel,
  applyButtonId,
}: {
  plan: MediaRenamePlan;
  applying: boolean;
  applyDisabled: boolean;
  onApply: () => void;
  // Omit to render the plan without a way to dismiss it.
  onCancel?: () => void;
  applyButtonId?: string;
}) {
  const t = useTranslate();

  return (
    <div
      id={applyButtonId ? `${applyButtonId}-plan` : undefined}
      className="mt-3 space-y-3"
    >
      <MediaRenamePlanDetails plan={plan} />
      <div className="flex justify-end gap-2">
        {onCancel ? (
          <Button
            id={applyButtonId ? `${applyButtonId}-cancel` : undefined}
            data-ui="media-rename-plan-cancel"
            size="sm"
            type="button"
            variant="outline"
            onClick={onCancel}
            disabled={applying}
          >
            {t("label.cancel")}
          </Button>
        ) : null}
        <Button
          id={applyButtonId}
          size="sm"
          type="button"
          onClick={onApply}
          disabled={applyDisabled}
        >
          {applying ? t("rename.applying") : t("rename.applyButton")}
        </Button>
      </div>
    </div>
  );
}
