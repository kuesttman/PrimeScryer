import * as React from "react";
import { useClient } from "urql";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Button } from "@/components/ui/button";
import {
  type DriveAccountNotice,
  DriveAccountsPanel,
} from "@/components/views/settings/google-drive/drive-accounts-panel";
import { DriveConnectPanel } from "@/components/views/settings/google-drive/drive-connect-panel";
import {
  DriveFolderPickerDialog,
  type DrivePlace,
} from "@/components/views/settings/google-drive/drive-folder-picker-dialog";
import {
  MUTED_TEXT_CLASS,
  PANEL_CLASS,
} from "@/components/views/settings/google-drive/panel-classes";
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
  testDriveAccountMutation,
} from "@/lib/graphql/drive";
import { userFacingGraphQlErrorMessage } from "@/lib/graphql/error-message";
import {
  DRIVE_MAX_KEY_FILE_BYTES,
  type DriveAccount,
  type DriveAccountTest,
  type DriveRoot,
  type DriveUploadPayload,
  type DriveUploadRow,
  uploadDriveKeys,
} from "@/lib/utils/drive";
import {
  driveReasonText,
  isDriveAccessDenied,
} from "@/lib/utils/drive-error-message";
import { cn } from "@/lib/utils";

type Load = {
  loading: boolean;
  error: string | null;
  denied: boolean;
  data: { accounts: DriveAccount[]; roots: DriveRoot[] } | null;
};

type Removal =
  | { kind: "account"; account: DriveAccount }
  | { kind: "root"; root: DriveRoot };

export function SettingsGoogleDriveContainer() {
  const client = useClient();
  const t = useTranslate();
  const showStatus = useGlobalStatus();

  const [load, setLoad] = React.useState<Load>({
    loading: true,
    error: null,
    denied: false,
    data: null,
  });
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
  const readTicket = React.useRef(0);

  const message = React.useCallback(
    (error: unknown) =>
      userFacingGraphQlErrorMessage(error, t("drive.actionFailed"), t),
    [t],
  );

  const reload = React.useCallback(async () => {
    const ticket = ++readTicket.current;
    setLoad((current) => ({ ...current, loading: true }));
    const result = await client
      .query<{ driveAccounts: DriveAccount[]; driveRoots: DriveRoot[] }>(
        driveConnectionsQuery,
        {},
        { requestPolicy: "network-only" },
      )
      .toPromise();
    if (ticket !== readTicket.current) return;
    if (result.error || !result.data) {
      setLoad((current) => ({
        loading: false,
        error: userFacingGraphQlErrorMessage(
          result.error,
          t("drive.loadError"),
          t,
        ),
        denied: isDriveAccessDenied(result.error),
        data: current.data,
      }));
      return;
    }
    setLoad({
      loading: false,
      error: null,
      denied: false,
      data: {
        accounts: result.data.driveAccounts,
        roots: result.data.driveRoots,
      },
    });
  }, [client, t]);

  React.useEffect(() => {
    void reload();
    return () => {
      readTicket.current += 1;
    };
  }, [reload]);

  const setNotice = (id: string, notice: DriveAccountNotice | null) =>
    setNotices((current) => {
      const next = { ...current };
      if (notice) next[id] = notice;
      else delete next[id];
      return next;
    });

  const handleFiles = async (files: File[]) => {
    setUploading(true);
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
      if (outcome.rows.some((row) => row.status === "ACCEPTED")) await reload();
    } else if (outcome.kind === "refused") {
      setUploadError(driveReasonText(outcome.reason, t));
    } else {
      setUploadError(message(outcome.error));
    }
    setUploading(false);
  };

  /** One action on one account, its refusal shown on that account. */
  const onAccount = async (
    account: DriveAccount,
    act: () => Promise<{ error?: unknown; ok: boolean }>,
    done?: string,
  ) => {
    setBusyId(account.id);
    setNotice(account.id, null);
    const { ok, error } = await act();
    if (!ok) {
      setNotice(account.id, { kind: "error", message: message(error) });
    } else {
      if (done) showStatus(done, { level: "SUCCESS" });
      await reload();
    }
    setBusyId(null);
  };

  const handleTest = async (account: DriveAccount) => {
    setBusyId(account.id);
    setNotice(account.id, null);
    const result = await client
      .mutation<{ testDriveAccount?: DriveAccountTest }>(
        testDriveAccountMutation,
        { accountId: account.id },
      )
      .toPromise();
    const test = result.data?.testDriveAccount;
    if (result.error || !test) {
      setNotice(account.id, { kind: "error", message: message(result.error) });
    } else {
      setNotice(account.id, { kind: "test", test });
      await reload();
    }
    setBusyId(null);
  };

  const handleMakePrimary = (account: DriveAccount) =>
    onAccount(
      account,
      async () => {
        const result = await client
          .mutation<{ setPrimaryDriveAccount?: boolean }>(
            setPrimaryDriveAccountMutation,
            { accountId: account.id },
          )
          .toPromise();
        return {
          ok: !result.error && !!result.data?.setPrimaryDriveAccount,
          error: result.error,
        };
      },
      t("drive.accounts.primaryDone", { email: account.email }),
    );

  const handleReplaceChosen = async (file: File) => {
    const account = replaceTargetRef.current;
    replaceTargetRef.current = null;
    if (!account) return;
    if (file.size > DRIVE_MAX_KEY_FILE_BYTES) {
      setNotice(account.id, {
        kind: "error",
        message: driveReasonText("DRIVE_KEY_FILE_TOO_LARGE", t),
      });
      return;
    }
    await onAccount(
      account,
      async () => {
        const result = await client
          .mutation<{ replaceDriveAccountKey?: boolean }>(
            replaceDriveAccountKeyMutation,
            { accountId: account.id, keyFile: await file.text() },
          )
          .toPromise();
        return {
          ok: !result.error && !!result.data?.replaceDriveAccountKey,
          error: result.error,
        };
      },
      t("drive.accounts.keyReplaced", { email: account.email }),
    );
  };

  const askRemoval = (next: Removal | null) => {
    setRemoveError(null);
    setRemoval(next);
  };

  const confirmRemoval = async () => {
    if (!removal) return;
    setRemoving(true);
    setRemoveError(null);
    const result =
      removal.kind === "account"
        ? await client
            .mutation<{ removeDriveAccount?: boolean }>(
              removeDriveAccountMutation,
              { accountId: removal.account.id },
            )
            .toPromise()
        : await client
            .mutation<{ removeDriveRoot?: boolean }>(removeDriveRootMutation, {
              driveId: removal.root.driveId,
            })
            .toPromise();
    if (result.error || !result.data) {
      setRemoveError(message(result.error));
    } else {
      setRemoval(null);
      showStatus(t("drive.removed"), { level: "SUCCESS" });
      await reload();
    }
    setRemoving(false);
  };

  const openPicker = (path: DrivePlace[]) => {
    setRootError(null);
    setPicker(path);
  };

  const handleChooseRoot = async (driveId: string, folderId: string) => {
    setSavingRoot(true);
    setRootError(null);
    const result = await client
      .mutation<{ saveDriveRoot?: { driveId: string } }>(
        saveDriveRootMutation,
        { driveId, folderId },
      )
      .toPromise();
    if (result.error || !result.data?.saveDriveRoot) {
      setRootError(message(result.error));
    } else {
      setPicker(null);
      showStatus(t("drive.roots.saved"), { level: "SUCCESS" });
      await reload();
    }
    setSavingRoot(false);
  };

  const { data } = load;

  if (!data) {
    return (
      <div id="settings-drive-section" className="text-sm">
        <section className={cn(PANEL_CLASS, "p-4 sm:p-5")}>
          {load.error ? (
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
                {load.denied ? t("drive.denied") : load.error}
              </span>
              {load.denied ? null : (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={load.loading}
                  onClick={() => void reload()}
                >
                  {t("label.retry")}
                </Button>
              )}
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
  return (
    <div id="settings-drive-section" className="space-y-4 text-sm">
      <p className={MUTED_TEXT_CLASS}>{t("drive.intro")}</p>
      {load.error ? (
        <p role="alert" className="text-[var(--scry-danger-text)]">
          {load.error}
        </p>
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
          onRemove={(account) => askRemoval({ kind: "account", account })}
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
      />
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
          onClose={() => setPicker(null)}
        />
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
            : t("drive.accounts.removeConfirm", {
                email: removal?.account.email ?? "",
              })
        }
        confirmLabel={t("drive.accounts.remove")}
        cancelLabel={t("label.cancel")}
        confirmButtonId="settings-drive-remove-confirm"
        isBusy={removing}
        onConfirm={confirmRemoval}
        onCancel={() => askRemoval(null)}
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
