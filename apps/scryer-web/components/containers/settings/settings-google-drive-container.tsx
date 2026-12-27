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
  type DriveLoad,
  type DriveRoot,
  type DriveUploadPayload,
  type DriveUploadRow,
  createCoalescedRun,
  driveLoadAnswered,
  settleDriveAction,
  uploadDriveKeys,
} from "@/lib/utils/drive";
import {
  driveReasonText,
  isDriveAccessDenied,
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
      .toPromise();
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

  const handleFiles = async (files: File[]) => {
    setUploading(true);
    setUploadError(null);
    setResults(null);
    try {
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
        if (outcome.rows.some((row) => row.status === "ACCEPTED")) {
          await reload();
        }
      } else if (outcome.kind === "refused") {
        setUploadError(driveReasonText(outcome.reason, t));
      } else if (outcome.kind === "unreadable") {
        setUploadError(t("drive.upload.unreadable"));
      } else {
        setUploadError(message(outcome.error));
      }
    } finally {
      setUploading(false);
    }
  };

  /** One action on one account, what it has to say shown on that account. */
  const onAccount = async (account: DriveAccount, act: () => Promise<void>) => {
    setBusyId(account.id);
    setNotice(account.id, null);
    try {
      await act();
    } finally {
      setBusyId(null);
    }
  };

  const fail = (account: DriveAccount, text: string) =>
    setNotice(account.id, { kind: "error", message: text });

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
      await reload();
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
    if (!outcome.ok) return fail(account, message(outcome.error));
    showStatus(done, { level: "SUCCESS" });
    await reload();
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
        return fail(account, t("drive.upload.unreadable"));
      }
      await change(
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

  const confirmRemoval = async () => {
    if (!removal) return;
    setRemoving(true);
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
    } else {
      setPicker(null);
      showStatus(t("drive.roots.saved"), { level: "SUCCESS" });
      await reload();
    }
    setSavingRoot(false);
  };

  const { data } = load;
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
