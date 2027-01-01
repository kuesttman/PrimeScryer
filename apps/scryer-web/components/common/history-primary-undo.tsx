import { useState } from "react";
import { useClient } from "urql";
import { RotateCcw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { useGlobalStatus } from "@/lib/context/global-status-context";
import { useTranslate } from "@/lib/context/translate-context";
import {
  hasGraphQlErrorReason,
  userFacingGraphQlErrorMessage,
} from "@/lib/graphql/error-message";
import { buildPrimaryFileMutation } from "@/lib/graphql/mutations";
import type { PrimaryFileChange } from "@/lib/types/titles";

export function HistoryPrimaryUndo({
  titleId,
  previous,
  change,
  blocked,
  onRestored,
}: {
  titleId: string;
  previous: string;
  change: PrimaryFileChange;
  blocked?: string;
  onRestored?: () => void;
}) {
  const t = useTranslate();
  const client = useClient();
  const setGlobalStatus = useGlobalStatus();
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [refusal, setRefusal] = useState<string | null>(null);
  const [restored, setRestored] = useState(false);

  async function restore() {
    setSaving(true);
    try {
      const { mutation, variables } = buildPrimaryFileMutation(titleId, change);
      const { data, error } = await client
        .mutation(mutation, variables)
        .toPromise();
      if (error) throw error;
      if (!data) throw new Error(t("status.apiError"));
      setOpen(false);
      setRestored(true);
      setGlobalStatus(t("status.primaryFileUpdated"), { level: "SUCCESS" });
      onRestored?.();
    } catch (error) {
      const message = userFacingGraphQlErrorMessage(
        error,
        t("status.apiError"),
        t,
      );
      if (
        hasGraphQlErrorReason(
          error,
          "CATALOG_PRIMARY_UNDO_STALE",
          "VALIDATION_ERROR",
        ) ||
        hasGraphQlErrorReason(
          error,
          "CATALOG_PRIMARY_UNDO_FILE_MISSING",
          "VALIDATION_ERROR",
        )
      ) {
        setOpen(false);
        setRefusal(message);
      }
      setGlobalStatus(message, { level: "ERROR" });
    } finally {
      setSaving(false);
    }
  }

  if (restored) return null;
  if (blocked || refusal) {
    return (
      <p className="text-xs text-muted-foreground" role="status">
        {blocked ? t(blocked) : refusal}
      </p>
    );
  }
  return (
    <>
      <Button
        type="button"
        variant="outline"
        size="xs"
        onClick={() => setOpen(true)}
      >
        <RotateCcw />
        {t("catalogComparison.undo")}
      </Button>
      <ConfirmDialog
        open={open}
        title={t("mediaFile.makePrimary")}
        description={t("history.undoAutomaticPrimary")}
        confirmLabel={t("mediaFile.makePrimary")}
        confirmButtonVariant="primary"
        cancelLabel={t("label.cancel")}
        onCancel={() => {
          if (!saving) setOpen(false);
        }}
        onConfirm={restore}
        isBusy={saving}
      >
        <p className="break-all text-sm">{previous}</p>
      </ConfirmDialog>
    </>
  );
}
