import * as React from "react";
import { useClient } from "urql";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Button } from "@/components/ui/button";
import {
  type DriveAccountNotice,
  DriveAccountsPanel,
} from "@/components/views/settings/google-drive/drive-accounts-panel";
import { DriveOAuthDialog } from "@/components/views/settings/google-drive/drive-oauth-dialog";
import { DriveConnectPanel } from "@/components/views/settings/google-drive/drive-connect-panel";
import {
  DriveFolderPickerDialog,
  type DrivePlace,
} from "@/components/views/settings/google-drive/drive-folder-picker-dialog";
import {
  MUTED_TEXT_CLASS,
  PANEL_CLASS,
} from "@/components/views/settings/google-drive/panel-classes";
import { IntakeExecutionHistory } from "@/components/views/settings/google-drive/intake-execution-history";
import type { ExecutionRun } from "@/lib/utils/intake-execution-run";
import { IntakeInventoryPanel } from "@/components/views/settings/google-drive/intake-inventory-panel";
import { DriveRootsPanel } from "@/components/views/settings/google-drive/drive-roots-panel";
import { useGlobalStatus } from "@/lib/context/global-status-context";
import { useTranslate } from "@/lib/context/translate-context";
import {
  addDriveServiceAccountsMutation,
  driveConnectionsQuery,
  removeDriveAccountMutation,
  removeDriveRootMutation,
  replaceDriveAccountKeyMutation,
  saveDriveRootMutation,
  setPrimaryDriveAccountMutation,
  setDriveAccountWriteAccessMutation,
  testDriveAccountMutation,
} from "@/lib/graphql/drive";
import {
  hasGraphQlErrorReason,
  userFacingGraphQlErrorMessage,
} from "@/lib/graphql/error-message";
import { selectorId } from "@/lib/utils/dom-ids";
import {
  DRIVE_MAX_KEY_FILE_BYTES,
  type DriveAccount,
  type DriveAccountTest,
  type DriveLoad,
  type DriveOAuthStart,
  type DriveRoot,
  type DriveUploadPayload,
  type DriveUploadRow,
  createCoalescedRun,
  driveLoadAnswered,
  runThenReload,
  settleDriveAction,
  uploadDriveKeys,
} from "@/lib/utils/drive";
import {
  driveReasonText,
  isDriveAccessDenied,
  isDriveOAuthRevoked,
} from "@/lib/utils/drive-error-message";
import { cn } from "@/lib/utils";

type Connections = { accounts: DriveAccount[]; roots: DriveRoot[] };

type Removal =
  | { kind: "account"; account: DriveAccount }
  | { kind: "root"; root: DriveRoot };

export function SettingsGoogleDriveContainer() {
  const client = useClient();
  const t = useTranslate();
  const showStatus = useGlobalStatus();

  const [load, setLoad] = React.useState<DriveLoad<Connections>>({
    loading: true,
    data: null,
    failed: false,
    error: null,
    denied: false,
  });
  const [execution, setExecution] = React.useState<{
    id: string;
    initial?: ExecutionRun;
  } | null>(null);
  const [oauth, setOAuth] = React.useState<{
    account?: DriveAccount;
    writeConsent?: DriveOAuthStart;
  } | null>(null);
  const [writeConfirmation, setWriteConfirmation] = React.useState<{
    account: DriveAccount;
    enabled: boolean;
  } | null>(null);
  const [writeError, setWriteError] = React.useState<string | null>(null);
  const movingToConsent = React.useRef(false);
  const [uploading, setUploading] = React.useState(false);
  const [uploadError, setUploadError] = React.useState<string | null>(null);
  const [results, setResults] = React.useState<DriveUploadRow[] | null>(null);
  const [busyId, setBusyId] = React.useState<string | null>(null);
  const [notices, setNotices] = React.useState<
    Record<string, DriveAccountNotice>
  >({});
  const [removal, setRemoval] = React.useState<Removal | null>(null);
  const [removing, setRemoving] = React.useState(false);
  const [removeError, setRemoveError] = React.useState<string | null>(null);
  const [picker, setPicker] = React.useState<DrivePlace[] | null>(null);
  const [savingRoot, setSavingRoot] = React.useState(false);
  const [rootError, setRootError] = React.useState<string | null>(null);
  const replaceInputRef = React.useRef<HTMLInputElement>(null);
  const replaceTargetRef = React.useRef<DriveAccount | null>(null);
  const mounted = React.useRef(true);

  const message = React.useCallback(
    (error: unknown) =>
      userFacingGraphQlErrorMessage(error, t("drive.actionFailed"), t),
    [t],
  );

  const read = React.useCallback(async () => {
    setLoad((current) => ({ ...current, loading: true }));
    const result = await client
      .query<{ driveAccounts: DriveAccount[]; driveRoots: DriveRoot[] }>(
        driveConnectionsQuery,
        {},
        { requestPolicy: "network-only" },
      )
      .toPromise()
      .then(
        ({ data, error }) => ({ data, error: error as unknown }),
        (error: unknown) => ({ data: undefined, error }),
      );
    if (!mounted.current) return;
    setLoad((current) =>
      driveLoadAnswered(
        current,
        {
          data: result.data && {
            accounts: result.data.driveAccounts,
            roots: result.data.driveRoots,
          },
          error: result.error,
        },
        isDriveAccessDenied(result.error),
      ),
    );
  }, [client]);
  // Actions that end together read the lists once more, never side by side.
  const [{ latest, reload }] = React.useState(() => {
    const latest = { read: () => Promise.resolve() };
    return { latest, reload: createCoalescedRun(() => latest.read()) };
  });
  // Declared before the effect of the first read, so that read goes through.
  React.useEffect(() => {
    latest.read = read;
  }, [latest, read]);

  React.useEffect(() => {
    mounted.current = true;
    void reload();
    return () => {
      mounted.current = false;
    };
  }, [reload]);

  const setNotice = (id: string, notice: DriveAccountNotice | null) =>
    setNotices((current) => {
      const next = { ...current };
      if (notice) next[id] = notice;
      else delete next[id];
      return next;
    });

  const handleFiles = (files: File[]) =>
    runThenReload(
      setUploading,
      async () => {
        setUploadError(null);
        setResults(null);
        const outcome = await uploadDriveKeys(files, async (keyFiles) => {
          const result = await client
            .mutation<{ addDriveServiceAccounts?: DriveUploadPayload[] }>(
              addDriveServiceAccountsMutation,
              { keyFiles },
            )
            .toPromise();
          const rows = result.data?.addDriveServiceAccounts;
          if (result.error || !rows) throw result.error;
          return rows;
        });
        if (outcome.kind === "done") {
          setResults(outcome.rows);
          return outcome.rows.some((row) => row.status === "ACCEPTED");
        }
        setUploadError(
          outcome.kind === "refused"
            ? driveReasonText(outcome.reason, t)
            : outcome.kind === "unreadable"
              ? t("drive.upload.unreadable", { file: outcome.fileName })
              : message(outcome.error),
        );
        return false;
      },
      reload,
    );

  /**
   * One action on one account, what it has to say shown on that account. It
   * answers whether the lists have to be read again.
   */
  const onAccount = (account: DriveAccount, act: () => Promise<boolean>) =>
    runThenReload(
      (running) => setBusyId(running ? account.id : null),
      () => {
        setNotice(account.id, null);
        return act();
      },
      reload,
    );

  const fail = (account: DriveAccount, text: string) => {
    setNotice(account.id, { kind: "error", message: text });
    return false;
  };

  const handleWriteAccess = (account: DriveAccount, enabled: boolean) =>
    onAccount(account, async () => {
      setWriteError(null);
      const result = await client
        .mutation<{ setDriveAccountWriteAccess: DriveOAuthStart | null }>(
          setDriveAccountWriteAccessMutation,
          {
            accountId: account.id,
            expectedRevision: account.writeRevision,
            enabled,
          },
        )
        .toPromise()
        .then(
          ({ data, error }) => ({ data, error: error as unknown }),
          (error: unknown) => ({ data: undefined, error }),
        );
      if (result.error || !result.data) {
        if (enabled || account.kind === "OAUTH_USER")
          setWriteError(message(result.error));
        else fail(account, message(result.error));
        return hasGraphQlErrorReason(
          result.error,
          "DRIVE_WRITE_REVISION_CONFLICT",
          "VALIDATION_ERROR",
        );
      }
      const consent = result.data.setDriveAccountWriteAccess;
      setWriteConfirmation(null);
      if (consent) {
        movingToConsent.current = true;
        setOAuth({ account, writeConsent: consent });
        return false;
      }
      return true;
    });

  const handleTest = (account: DriveAccount) =>
    onAccount(account, async () => {
      const outcome = await settleDriveAction<DriveAccountTest>(
        () =>
          client
            .mutation<{ testDriveAccount?: DriveAccountTest }>(
              testDriveAccountMutation,
              { accountId: account.id },
            )
            .toPromise(),
        "testDriveAccount",
      );
      if (!outcome.ok) return fail(account, message(outcome.error));
      setNotice(account.id, { kind: "test", test: outcome.value });
      return true;
    });

  /** A change of one account that answers whether it was made. */
  const change = async (
    account: DriveAccount,
    mutation: string,
    field: string,
    variables: Record<string, string>,
    done: string,
  ) => {
    const outcome = await settleDriveAction<boolean>(
      () =>
        client
          .mutation<Record<string, boolean>>(mutation, {
            accountId: account.id,
            ...variables,
          })
          .toPromise(),
      field,
    );
    if (!outcome.ok) {
      fail(account, message(outcome.error));
      return isDriveOAuthRevoked(outcome.error);
    }
    showStatus(done, { level: "SUCCESS" });
    return true;
  };

  const handleMakePrimary = (account: DriveAccount) =>
    onAccount(account, () =>
      change(
        account,
        setPrimaryDriveAccountMutation,
        "setPrimaryDriveAccount",
        {},
        t("drive.accounts.primaryDone", { email: account.email }),
      ),
    );

  const handleReplaceChosen = async (file: File) => {
    const account = replaceTargetRef.current;
    replaceTargetRef.current = null;
    if (!account) return;
    await onAccount(account, async () => {
      if (file.size > DRIVE_MAX_KEY_FILE_BYTES) {
        return fail(account, driveReasonText("DRIVE_KEY_FILE_TOO_LARGE", t));
      }
      let keyFile: string;
      try {
        keyFile = await file.text();
      } catch {
        return fail(account, t("drive.upload.unreadable", { file: file.name }));
      }
      return change(
        account,
        replaceDriveAccountKeyMutation,
        "replaceDriveAccountKey",
        { keyFile },
        t("drive.accounts.keyReplaced", { email: account.email }),
      );
    });
  };

  const askRemoval = (next: Removal | null) => {
    setRemoveError(null);
    setRemoval(next);
  };

  const removeChosen = async (removal: Removal) => {
    setRemoveError(null);
    const outcome = await settleDriveAction<boolean>(
      () =>
        removal.kind === "account"
          ? client
              .mutation<Record<string, boolean>>(removeDriveAccountMutation, {
                accountId: removal.account.id,
              })
              .toPromise()
          : client
              .mutation<Record<string, boolean>>(removeDriveRootMutation, {
                driveId: removal.root.driveId,
              })
              .toPromise(),
      removal.kind === "account" ? "removeDriveAccount" : "removeDriveRoot",
    );
    if (!outcome.ok) {
      setRemoveError(message(outcome.error));
      return false;
    }
    setRemoval(null);
    showStatus(t("drive.removed"), { level: "SUCCESS" });
    return true;
  };

  const confirmRemoval = async () => {
    if (!removal) return;
    await runThenReload(setRemoving, () => removeChosen(removal), reload);
  };

  const openPicker = (path: DrivePlace[]) => {
    setRootError(null);
    setPicker(path);
  };

  const handleChooseRoot = (driveId: string, folderId: string) =>
    runThenReload(
      setSavingRoot,
      async () => {
        setRootError(null);
        const outcome = await settleDriveAction<{ driveId: string }>(
          () =>
            client
              .mutation<{ saveDriveRoot?: { driveId: string } }>(
                saveDriveRootMutation,
                { driveId, folderId },
              )
              .toPromise(),
          "saveDriveRoot",
        );
        if (!outcome.ok) {
          setRootError(message(outcome.error));
          return isDriveOAuthRevoked(outcome.error);
        }
        setPicker(null);
        showStatus(t("drive.roots.saved"), { level: "SUCCESS" });
        return true;
      },
      reload,
    );

  const { data } = load;
  const writeAction = writeConfirmation?.enabled
    ? "drive.write.enable"
    : "drive.write.disable";
  const loadError = load.failed
    ? userFacingGraphQlErrorMessage(load.error, t("drive.loadError"), t)
    : null;
  const retryButton = (
    <Button
      id="settings-drive-retry"
      type="button"
      variant="outline"
      size="sm"
      disabled={load.loading}
      onClick={() => void reload()}
    >
      {t("label.retry")}
    </Button>
  );

  if (!data) {
    return (
      <div id="settings-drive-section" className="text-sm">
        <section className={cn(PANEL_CLASS, "p-4 sm:p-5")}>
          {loadError ? (
            <div
              role="alert"
              className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between"
            >
              <span
                id={
                  load.denied ? "settings-drive-denied" : "settings-drive-error"
                }
                className="text-[var(--scry-danger-text)]"
              >
                {load.denied ? t("drive.denied") : loadError}
              </span>
              {load.denied ? null : retryButton}
            </div>
          ) : (
            <p role="status" className={MUTED_TEXT_CLASS}>
              {t("label.loading")}
            </p>
          )}
        </section>
      </div>
    );
  }

  const connected = data.accounts.length > 0;
  const writeEnabled = data.accounts.some(
    (account) => account.isPrimary && account.writeEnabled,
  );
  return (
    <div id="settings-drive-section" className="space-y-4 text-sm">
      <p className={MUTED_TEXT_CLASS}>{t("drive.intro")}</p>
      {loadError ? (
        <div role="alert" className="flex flex-wrap items-center gap-3">
          <p className="text-[var(--scry-danger-text)]">{loadError}</p>
          {retryButton}
        </div>
      ) : null}
      {connected ? (
        <DriveAccountsPanel
          accounts={data.accounts}
          busyId={busyId}
          notices={notices}
          onTest={(account) => void handleTest(account)}
          onMakePrimary={(account) => void handleMakePrimary(account)}
          onReplaceKey={(account) => {
            replaceTargetRef.current = account;
            replaceInputRef.current?.click();
          }}
          onGoogleConnect={(account) => setOAuth({ account })}
          onRemove={(account) => askRemoval({ kind: "account", account })}
          onWriteAccess={(account) => {
            if (account.writeEnabled && account.kind === "SERVICE_ACCOUNT") {
              void handleWriteAccess(account, false);
            } else {
              setWriteError(null);
              setWriteConfirmation({ account, enabled: !account.writeEnabled });
            }
          }}
        />
      ) : null}
      {data.roots.length > 0 ? (
        <IntakeInventoryPanel
          roots={data.roots}
          writeEnabled={writeEnabled}
          onApproved={(run) => setExecution({ id: run.id, initial: run })}
        />
      ) : null}
      {connected || data.roots.length > 0 || execution ? (
        <IntakeExecutionHistory
          selected={execution}
          writeEnabled={writeEnabled}
          onSelect={setExecution}
        />
      ) : null}
      {connected || data.roots.length > 0 ? (
        <DriveRootsPanel
          roots={data.roots}
          onAdd={() => openPicker([])}
          onChange={(root) =>
            openPicker([{ id: root.driveId, name: root.driveName }])
          }
          onRemove={(root) => askRemoval({ kind: "root", root })}
        />
      ) : null}
      <DriveConnectPanel
        firstAccount={!connected}
        uploading={uploading}
        error={uploadError}
        results={results}
        onFiles={(files) => void handleFiles(files)}
        onGoogleConnect={() => setOAuth({})}
      />
      {oauth ? (
        <DriveOAuthDialog
          account={oauth.account}
          writeConsent={oauth.writeConsent}
          onCloseAutoFocus={(event) => {
            if (oauth.writeConsent && oauth.account) {
              event.preventDefault();
              document
                .getElementById(
                  selectorId(
                    "settings-drive-account-write-access",
                    oauth.account.id,
                  ),
                )
                ?.focus();
            }
          }}
          onClose={() => setOAuth(null)}
          onConnected={() => {
            if (oauth.account) setNotice(oauth.account.id, null);
            setOAuth(null);
            void reload();
          }}
        />
      ) : null}
      <input
        ref={replaceInputRef}
        id="settings-drive-replace-input"
        type="file"
        accept=".json,application/json"
        className="hidden"
        onChange={(event) => {
          const file = event.target.files?.[0];
          event.target.value = "";
          if (file) void handleReplaceChosen(file);
        }}
      />
      {picker ? (
        <DriveFolderPickerDialog
          initialPath={picker}
          saving={savingRoot}
          error={rootError}
          onChoose={(driveId, folderId) =>
            void handleChooseRoot(driveId, folderId)
          }
          onRevoked={reload}
          onClose={() => setPicker(null)}
        />
      ) : null}
      {writeConfirmation ? (
        <ConfirmDialog
          open
          title={t(writeAction)}
          description={
            writeConfirmation.enabled
              ? t("drive.write.confirm", {
                  email: writeConfirmation.account.email,
                })
              : t("drive.write.confirmDisableOAuth")
          }
          confirmLabel={t(busyId ? "label.loading" : writeAction)}
          cancelLabel={t("label.cancel")}
          confirmButtonVariant="default"
          isBusy={busyId !== null}
          onConfirm={() =>
            handleWriteAccess(
              writeConfirmation.account,
              writeConfirmation.enabled,
            )
          }
          onCancel={() => {
            if (!busyId) setWriteConfirmation(null);
          }}
          onCloseAutoFocus={(event) => {
            if (movingToConsent.current) {
              movingToConsent.current = false;
              event.preventDefault();
            }
          }}
        >
          {writeError ? (
            <p role="alert" className="text-xs text-[var(--scry-danger-text)]">
              {writeError}
            </p>
          ) : null}
        </ConfirmDialog>
      ) : null}
      <ConfirmDialog
        open={removal !== null}
        title={
          removal?.kind === "root"
            ? t("drive.roots.removeTitle")
            : t("drive.accounts.removeTitle")
        }
        description={
          removal?.kind === "root"
            ? t("drive.roots.removeConfirm", { drive: removal.root.driveName })
            : t(
                removal?.account.kind === "OAUTH_USER"
                  ? "drive.oauth.removeConfirm"
                  : "drive.accounts.removeConfirm",
                { email: removal?.account.email ?? "" },
              )
        }
        confirmLabel={t("drive.accounts.remove")}
        cancelLabel={t("label.cancel")}
        confirmButtonId="settings-drive-remove-confirm"
        isBusy={removing}
        onConfirm={confirmRemoval}
        // Escape must not drop a refusal still on its way.
        onCancel={() => (removing ? undefined : askRemoval(null))}
      >
        {removeError ? (
          <p role="alert" className="text-xs text-[var(--scry-danger-text)]">
            {removeError}
          </p>
        ) : null}
      </ConfirmDialog>
    </div>
  );
}
