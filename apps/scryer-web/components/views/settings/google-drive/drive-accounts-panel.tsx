import { CheckCircle2, CircleDashed, XCircle } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { formatUiDateTime } from "@/lib/utils/date-format";
import { selectorId } from "@/lib/utils/dom-ids";
import {
  type DriveAccount,
  type DriveAccountTest,
  driveAccountStatus,
} from "@/lib/utils/drive";
import { driveReasonText } from "@/lib/utils/drive-error-message";
import { cn } from "@/lib/utils";

import { DriveRootDiagnostics } from "./drive-root-diagnostics";

import {
  MUTED_TEXT_CLASS,
  PANEL_CLASS,
  PANEL_HEADER_CLASS,
  PANEL_HELP_CLASS,
  PANEL_TITLE_CLASS,
} from "./panel-classes";

/** What the last action on one account left to say. */
export type DriveAccountNotice =
  { kind: "error"; message: string } | { kind: "test"; test: DriveAccountTest };

type DriveAccountsPanelProps = {
  accounts: DriveAccount[];
  busyId: string | null;
  notices: Readonly<Record<string, DriveAccountNotice>>;
  onTest: (account: DriveAccount) => void;
  onMakePrimary: (account: DriveAccount) => void;
  onReplaceKey: (account: DriveAccount) => void;
  onGoogleConnect: (account: DriveAccount) => void;
  onRemove: (account: DriveAccount) => void;
  onWriteAccess: (account: DriveAccount) => void;
};

function TestNotice({ test }: { test: DriveAccountTest }) {
  const t = useTranslate();
  if (!test.passed) {
    return (
      <p className="text-[var(--scry-danger-text)]">
        {test.reason
          ? driveReasonText(test.reason, t)
          : t("drive.status.failed")}
      </p>
    );
  }
  if (test.drives.length === 0) {
    return (
      <p className="text-[var(--scry-warning-text)]">
        {t("drive.test.noDrives")}
      </p>
    );
  }
  return (
    <div className="space-y-1">
      <p className="text-[var(--scry-ink2)]">{t("drive.test.drives")}</p>
      <ul className="flex flex-wrap gap-1">
        {test.drives.map((drive) => (
          <li key={drive.id} className="max-w-full">
            <Badge tone="outline" className="max-w-full">
              <span className="truncate">{drive.name}</span>
            </Badge>
          </li>
        ))}
      </ul>
      {test.moreDrives ? (
        <p className={MUTED_TEXT_CLASS}>{t("drive.test.moreDrives")}</p>
      ) : null}
      {test.drives.some((drive) => drive.abilities.deletePermanently) ? (
        <p className="text-[var(--scry-warning-text)]">
          {t("error.reason.DRIVE_ACCOUNT_CAN_DELETE")}
        </p>
      ) : null}
    </div>
  );
}

export function DriveAccountsPanel({
  accounts,
  busyId,
  notices,
  onTest,
  onMakePrimary,
  onReplaceKey,
  onGoogleConnect,
  onRemove,
  onWriteAccess,
}: DriveAccountsPanelProps) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();

  return (
    <section
      className={PANEL_CLASS}
      aria-labelledby="settings-drive-accounts-title"
    >
      <div className={PANEL_HEADER_CLASS}>
        <h2 id="settings-drive-accounts-title" className={PANEL_TITLE_CLASS}>
          {t("drive.accounts.title")}
        </h2>
        <p className={PANEL_HELP_CLASS}>{t("drive.accounts.help")}</p>
      </div>
      <ul className="divide-y divide-[var(--scry-border3)]">
        {accounts.map((account) => {
          const status = driveAccountStatus(account);
          const notice = notices[account.id];
          const google = account.kind === "OAUTH_USER";
          const revoked = status === "revoked";
          const replaceLabel = t(
            revoked
              ? "drive.oauth.reconnect"
              : google
                ? "drive.oauth.replace"
                : "drive.accounts.replaceKey",
          );
          const busy = busyId !== null;
          const id = (action: string) =>
            selectorId(`settings-drive-account-${action}`, account.id);
          const writeLabel = t(
            account.writeEnabled ? "drive.write.disable" : "drive.write.enable",
          );
          const actionLabel = (label: string) => `${label}: ${account.email}`;
          return (
            <li key={account.id} id={id("row")} className="space-y-2 px-4 py-3">
              <div className="flex flex-col gap-2 lg:flex-row lg:items-center lg:justify-between">
                <div className="min-w-0 space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="min-w-0 break-all font-medium text-[var(--scry-ink2)]">
                      {account.email}
                    </span>
                    {account.isPrimary ? (
                      <Badge tone="accent">{t("drive.accounts.primary")}</Badge>
                    ) : null}
                  </div>
                  <div
                    className={cn(
                      "flex flex-wrap items-center gap-2 text-[12.5px]",
                      MUTED_TEXT_CLASS,
                    )}
                  >
                    {status === "ok" ? (
                      <Badge tone="positive">
                        <CheckCircle2 aria-hidden="true" />
                        {t("drive.status.ok")}
                      </Badge>
                    ) : status === "failed" || revoked ? (
                      <Badge tone="negative">
                        <XCircle aria-hidden="true" />
                        {revoked
                          ? t("drive.oauth.revoked")
                          : t("drive.status.failed")}
                      </Badge>
                    ) : (
                      <Badge tone="neutral">
                        <CircleDashed aria-hidden="true" />
                        {t("drive.status.untested")}
                      </Badge>
                    )}
                    {account.lastTestedAt ? (
                      <span>
                        {formatUiDateTime(
                          account.lastTestedAt,
                          dateTimeFormat,
                          { fallback: account.lastTestedAt },
                        )}
                      </span>
                    ) : null}
                    <span>
                      {google
                        ? t("drive.oauth.kind")
                        : t("drive.accounts.keyId", { id: account.shortKeyId })}
                    </span>
                  </div>
                  {(status === "failed" || revoked) &&
                  account.lastTestReason &&
                  (revoked || notice?.kind !== "test") ? (
                    <p className="text-[12.5px] text-[var(--scry-danger-text)]">
                      {driveReasonText(account.lastTestReason, t)}
                    </p>
                  ) : null}
                </div>
                <div className="flex flex-wrap gap-2 lg:shrink-0 lg:justify-end">
                  <Button
                    id={id("test")}
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={busy}
                    aria-label={actionLabel(t("drive.accounts.test"))}
                    onClick={() => onTest(account)}
                  >
                    {busyId === account.id
                      ? t("label.loading")
                      : t("drive.accounts.test")}
                  </Button>
                  {account.isPrimary ? null : (
                    <Button
                      id={id("primary")}
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={busy}
                      aria-label={actionLabel(t("drive.accounts.makePrimary"))}
                      onClick={() => onMakePrimary(account)}
                    >
                      {t("drive.accounts.makePrimary")}
                    </Button>
                  )}
                  <Button
                    id={id("replace")}
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={busy}
                    aria-label={actionLabel(replaceLabel)}
                    onClick={() =>
                      google ? onGoogleConnect(account) : onReplaceKey(account)
                    }
                  >
                    {replaceLabel}
                  </Button>
                  <Button
                    id={id("remove")}
                    type="button"
                    variant="ghost"
                    size="sm"
                    className="text-[var(--scry-danger-text)]"
                    disabled={busy}
                    aria-label={actionLabel(t("drive.accounts.remove"))}
                    onClick={() => onRemove(account)}
                  >
                    {t("drive.accounts.remove")}
                  </Button>
                </div>
              </div>
              <div className="flex flex-wrap items-center gap-2">
                <Badge
                  tone={account.writeEnabled ? "accent" : "neutral"}
                  aria-live="polite"
                >
                  {t(
                    account.writeEnabled
                      ? "drive.write.enabled"
                      : "drive.write.readOnly",
                  )}
                </Badge>
                <Button
                  id={id("write-access")}
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={busy}
                  aria-label={actionLabel(writeLabel)}
                  onClick={() => onWriteAccess(account)}
                >
                  {writeLabel}
                </Button>
                <DriveRootDiagnostics account={account} />
              </div>
              <div aria-live="polite" className="text-[12.5px]">
                {notice?.kind === "error" ? (
                  <p className="text-[var(--scry-danger-text)]">
                    {notice.message}
                  </p>
                ) : notice?.kind === "test" && !revoked ? (
                  <TestNotice test={notice.test} />
                ) : null}
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
}
