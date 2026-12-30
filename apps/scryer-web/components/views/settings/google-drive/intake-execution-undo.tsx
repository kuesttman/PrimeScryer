import * as React from "react";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { DecisionTag } from "@/components/common/decision-tag";
import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import { hasGraphQlErrorReason } from "@/lib/graphql/error-message";
import {
  confirmIntakeUndoMutation,
  previewIntakeUndoQuery,
} from "@/lib/graphql/intake";
import {
  executionPath,
  undoLocations,
  type ExecutionRun,
  type UndoEffect,
} from "@/lib/utils/intake-execution-run";
import type { IntakePage } from "@/lib/utils/intake-identification";

import {
  IntakeExecutionError,
  IntakeExecutionLocations,
  IntakeExecutionPager,
  IntakeExecutionReason,
  formatIntakeCount,
  intakeDialogClass,
  intakeNetwork,
  isExecutionVersionChanged,
  useIntakeExecutionPage,
  useIntakeRunMutation,
} from "./intake-execution-parts";

type UndoPage = IntakePage<UndoEffect> & { version: number; fileCount: number };

export function IntakeExecutionUndo({
  run,
  groupId,
  writeEnabled,
  onClose,
  onConfirmed,
}: {
  run: ExecutionRun;
  groupId: string | null;
  writeEnabled: boolean;
  onClose: () => void;
  onConfirmed: (run: ExecutionRun) => void;
}) {
  const t = useTranslate();
  const executionId = run.id;
  const listing = useIntakeExecutionPage<UndoEffect, UndoPage>(
    previewIntakeUndoQuery,
    { executionId, groupId },
  );
  const mutation = useIntakeRunMutation();
  const [version, setVersion] = React.useState<number>();
  const [failure, setFailure] = React.useState<{ error: unknown } | null>(null);
  const [changed, setChanged] = React.useState(false);
  const page = listing.page;
  const versionMismatch =
    version !== undefined && page && version !== page.version;
  const expired = [listing.error, failure?.error].some((error) =>
    hasGraphQlErrorReason(error, "INTAKE_UNDO_EXPIRED", "VALIDATION_ERROR"),
  );
  const sourcePath = executionPath(run.sourceDriveName, run.sourceFolderName);

  React.useEffect(() => {
    if (!page || listing.pending) return;
    setVersion((current) => current ?? page.version);
  }, [listing.pending, page]);

  function reset() {
    setVersion(undefined);
    setFailure(null);
    setChanged(true);
    listing.first();
  }

  const canConfirm =
    writeEnabled &&
    !expired &&
    !listing.error &&
    !listing.pending &&
    !versionMismatch &&
    version !== undefined &&
    !!page?.fileCount;

  function confirm() {
    if (!canConfirm) return;
    const expectedVersion = version;
    setFailure(null);
    void mutation.send(
      confirmIntakeUndoMutation,
      { executionId, groupId, expectedVersion },
      (result) => {
        if (result.ok) onConfirmed(result.value);
        else if (isExecutionVersionChanged(result.error)) reset();
        else setFailure({ error: result.error });
      },
      ["undo", executionId, groupId, expectedVersion],
    );
  }

  return (
    <ConfirmDialog
      contentClassName={intakeDialogClass}
      open
      title={t(
        groupId ? "intake.archive.undoGroup" : "intake.archive.undoBatch",
      )}
      description={t("intake.archive.undoHelp")}
      confirmLabel={t("intake.archive.startMoves")}
      cancelLabel={t("label.close")}
      confirmButtonVariant="default"
      isBusy={mutation.busy}
      confirmDisabled={!canConfirm}
      onCancel={() => {
        if (!mutation.lock.current) onClose();
      }}
      onConfirm={confirm}
    >
      <div className="space-y-2 text-sm">
        {!writeEnabled ? (
          <p>
            {t("intake.archive.writeHelp", {
              accounts: t("drive.accounts.title"),
              action: t("drive.write.enable"),
            })}
          </p>
        ) : null}
        {changed || versionMismatch ? (
          <p role="status" className="text-[var(--scry-warning-text)]">
            {t("intake.archive.versionChanged")}
          </p>
        ) : null}
        {versionMismatch && !expired ? (
          <Button type="button" variant="outline" size="sm" onClick={reset}>
            {t("label.refresh")}
          </Button>
        ) : null}
        {(listing.pending && !page) || mutation.busy ? (
          <p role="status">
            {t(listing.pending ? "label.loading" : "label.saving")}
          </p>
        ) : null}
        {listing.error ? (
          <IntakeExecutionError
            error={listing.error}
            retry={expired ? undefined : () => listing.reload(intakeNetwork)}
          />
        ) : null}
        {failure ? (
          <IntakeExecutionError error={failure.error} mutation />
        ) : null}
        {sourcePath ? (
          <p className="wrap-anywhere">
            {t("intake.archive.origin", { path: sourcePath })}
          </p>
        ) : null}
        {page && !expired ? (
          <p>
            {t(
              page.fileCount > 0
                ? "intake.archive.returnFiles"
                : "intake.refusal.undoNotAvailable",
              {
                count: page.fileCount,
                files: formatIntakeCount(page.fileCount),
              },
            )}
          </p>
        ) : null}
        <ul className="space-y-2">
          {page?.items.map((item) => {
            const reason =
              item.reason ??
              (item.undoneByExecutionId ? "INTAKE_UNDO_ALREADY_DONE" : null);
            return (
              <li
                key={item.sequence}
                className="space-y-2 rounded-md border p-2"
              >
                <DecisionTag
                  label={t(reason ? "intake.archive.skipped" : "label.ready")}
                  symbol={reason ? "dash" : "move"}
                  tone={reason ? "warning" : "info"}
                />
                <IntakeExecutionLocations
                  locations={undoLocations(item, run)}
                />
                <IntakeExecutionReason code={reason} />
              </li>
            );
          })}
        </ul>
        <IntakeExecutionPager listing={listing} disabled={mutation.busy} />
      </div>
    </ConfirmDialog>
  );
}
