import { useQuery } from "urql";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { useTranslate } from "@/lib/context/translate-context";
import { driveRootDiagnosticsQuery } from "@/lib/graphql/drive";
import { userFacingGraphQlErrorMessage } from "@/lib/graphql/error-message";
import type { DriveAccount, DriveRootDiagnostic } from "@/lib/utils/drive";
import { driveReasonText } from "@/lib/utils/drive-error-message";

const CAPABILITIES = [
  ["canAddChildren", "drive.diagnostics.addChildren"],
  ["canMoveChildrenWithinDrive", "drive.diagnostics.moveWithin"],
  ["canMoveChildrenOutOfDrive", "drive.diagnostics.moveOut"],
  ["canRename", "drive.diagnostics.rename"],
  ["canCopy", "drive.diagnostics.copy"],
  ["canDelete", "drive.diagnostics.delete"],
] as const;

function RootDiagnosticsResults({ accountId }: { accountId: string }) {
  const t = useTranslate();
  const [{ data, error, fetching }, retry] = useQuery<{
    driveRootDiagnostics: DriveRootDiagnostic[];
  }>({
    query: driveRootDiagnosticsQuery,
    variables: { accountId },
    requestPolicy: "network-only",
  });

  if (fetching || (!data && !error)) {
    return <p role="status">{t("label.loading")}</p>;
  }
  if (error) {
    return (
      <>
        <p role="alert" className="text-[var(--scry-danger-text)]">
          {userFacingGraphQlErrorMessage(error, t("drive.actionFailed"), t)}
        </p>
        <Button
          type="button"
          size="sm"
          variant="outline"
          onClick={() => retry()}
        >
          {t("label.retry")}
        </Button>
      </>
    );
  }
  if (!data?.driveRootDiagnostics.length) {
    return <p role="status">{t("drive.roots.empty")}</p>;
  }

  return (
    <ul className="divide-y divide-border">
      {data.driveRootDiagnostics.map(
        ({ driveId, driveName, folderName, capabilities, reason }) => (
          <li key={driveId} className="space-y-2 py-3">
            <h3 className="break-words font-medium">{folderName}</h3>
            {driveName !== folderName ? (
              <p className="text-muted-foreground">
                {t("drive.roots.inDrive", { drive: driveName })}
              </p>
            ) : null}
            {reason ? <p role="status">{driveReasonText(reason, t)}</p> : null}
            {capabilities ? (
              <>
                <dl className="space-y-1">
                  {CAPABILITIES.map(([field, label]) => (
                    <div key={field} className="flex justify-between gap-3">
                      <dt>{t(label)}</dt>
                      <dd>
                        {t(
                          capabilities[field] === null
                            ? "label.unknown"
                            : capabilities[field]
                              ? "label.yes"
                              : "label.no",
                        )}
                      </dd>
                    </div>
                  ))}
                </dl>
                {capabilities.warnings.map((warning) => (
                  <p key={warning} className="text-[var(--scry-warning-text)]">
                    {driveReasonText(warning, t)}
                  </p>
                ))}
              </>
            ) : null}
          </li>
        ),
      )}
    </ul>
  );
}

export function DriveRootDiagnostics({ account }: { account: DriveAccount }) {
  const t = useTranslate();
  return (
    <Dialog>
      <DialogTrigger asChild>
        <Button
          type="button"
          variant="outline"
          size="sm"
          aria-label={t("drive.diagnostics.account", { email: account.email })}
        >
          {t("drive.diagnostics.title")}
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{t("drive.diagnostics.title")}</DialogTitle>
          <DialogDescription>
            {t("drive.diagnostics.account", { email: account.email })}
          </DialogDescription>
        </DialogHeader>
        <div aria-live="polite" aria-atomic="false">
          <RootDiagnosticsResults accountId={account.id} />
        </div>
      </DialogContent>
    </Dialog>
  );
}
