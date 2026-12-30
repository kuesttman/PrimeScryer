import * as React from "react";
import { Plus } from "lucide-react";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Button } from "@/components/ui/button";
import { CheckboxField } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  decimalInputProps,
  Input,
  sanitizeDecimal,
} from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { SingleSelectField } from "@/components/ui/select";
import { useTranslate } from "@/lib/context/translate-context";
import {
  MAX_CATALOG_SOURCE_ACCOUNTS,
  type CatalogAccountDraft,
  accountFilePending,
  addAccountDraft,
} from "@/lib/utils/catalog-source-accounts";
import type {
  CatalogSourceDraft,
  CatalogSourceOrigin,
} from "@/lib/utils/catalog-sources";

import {
  CatalogSourceAccountCard,
  accountNameFieldId,
} from "./catalog-source-account-card";

type CatalogSourceEditorDialogProps = {
  draft: CatalogSourceDraft | null;
  accounts: CatalogAccountDraft[] | null;
  accountsError: string | null;
  dirty: boolean;
  saving: boolean;
  saveBlocked?: boolean;
  error: string | null;
  onChange: (draft: CatalogSourceDraft) => void;
  onAccountsChange: React.Dispatch<React.SetStateAction<CatalogAccountDraft[]>>;
  checking: string | null;
  onCheck: (accountId: string) => void;
  onRetryAccounts: () => void;
  onSubmit: () => void;
  onClose: () => void;
};

export function CatalogSourceEditorDialog({
  draft,
  accounts,
  accountsError,
  dirty,
  saving,
  saveBlocked,
  error,
  onChange,
  onAccountsChange,
  checking,
  onCheck,
  onRetryAccounts,
  onSubmit,
  onClose,
}: CatalogSourceEditorDialogProps) {
  const t = useTranslate();
  const [confirmation, setConfirmation] = React.useState<
    "discard" | CatalogAccountDraft | null
  >(null);
  const [now, setNow] = React.useState(Date.now);
  const editorId = React.useId();
  const nextKey = React.useRef(0);
  const returnFocusRef = React.useRef<HTMLElement | null>(null);
  const addRef = React.useRef<HTMLButtonElement>(null);
  const pendingFocus = React.useRef<string | null>(null);
  const removedByConfirmation = React.useRef(false);
  const editing = draft?.id != null;
  const isUrlSource = draft?.origin === "URL";
  const filePending = isUrlSource && accounts?.some(accountFilePending);
  const atLimit =
    (accounts?.filter((row) => !row.removing).length ?? 0) >=
    MAX_CATALOG_SOURCE_ACCOUNTS;

  React.useLayoutEffect(() => {
    const target = pendingFocus.current;
    if (target) {
      pendingFocus.current = null;
      if (target === "add") addRef.current?.focus();
      else document.getElementById(accountNameFieldId(target))?.focus();
    }
  }, [accounts]);

  const update = <K extends keyof CatalogSourceDraft>(
    field: K,
    value: CatalogSourceDraft[K],
  ) => {
    if (draft) onChange({ ...draft, [field]: value });
  };

  const close = () => {
    if (saving || checking) return;
    if (dirty) setConfirmation("discard");
    else onClose();
  };

  const add = () => {
    if (!accounts) return;
    const labels = new Set(
      accounts.map((row) => row.label.trim() || row.defaultLabel),
    );
    let number = accounts.length + 1;
    let label = t("catalogSources.accounts.defaultName", { number });
    while (labels.has(label)) {
      number += 1;
      label = t("catalogSources.accounts.defaultName", { number });
    }
    const row = addAccountDraft(
      accounts,
      `new-${editorId}-${nextKey.current++}`,
      label,
    );
    if (!row) return;
    pendingFocus.current = row.key;
    onAccountsChange([...accounts, row]);
  };

  const remove = (row: CatalogAccountDraft) => {
    if (!accounts) return;
    if (row.saved) {
      setConfirmation(row);
    } else {
      pendingFocus.current = "add";
      onAccountsChange(accounts.filter((item) => item.key !== row.key));
    }
  };

  const confirm = () => {
    setConfirmation(null);
    if (confirmation === "discard") {
      onClose();
    } else if (confirmation && accounts) {
      removedByConfirmation.current = true;
      onAccountsChange(
        accounts.map((row) =>
          row.key === confirmation.key
            ? { ...row, removing: true, errorKey: undefined }
            : row,
        ),
      );
    }
  };

  return (
    <Dialog
      open={draft !== null}
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogContent
        id="settings-catalog-source-editor"
        className="max-h-[calc(100dvh-2rem)] grid-rows-[auto_minmax(0,1fr)_auto] overflow-hidden p-4 sm:max-w-2xl sm:p-6"
        showCloseButton={false}
        onInteractOutside={(event) => event.preventDefault()}
        onOpenAutoFocus={() => {
          returnFocusRef.current =
            document.activeElement instanceof HTMLElement
              ? document.activeElement
              : null;
          setNow(Date.now());
        }}
        onCloseAutoFocus={(event) => {
          if (returnFocusRef.current?.isConnected) {
            event.preventDefault();
            returnFocusRef.current.focus();
          }
          returnFocusRef.current = null;
        }}
      >
        <DialogHeader>
          <DialogTitle>
            {editing
              ? t("catalogSources.editTitle")
              : t("catalogSources.create")}
          </DialogTitle>
          <DialogDescription>
            {t("catalogSources.editorHelp")}
          </DialogDescription>
        </DialogHeader>
        {draft ? (
          <form
            id="settings-catalog-source-form"
            onSubmit={(event) => {
              event.preventDefault();
              if (
                !saving &&
                !checking &&
                !saveBlocked &&
                !filePending &&
                (!isUrlSource || accounts)
              ) {
                onSubmit();
              }
            }}
            noValidate
            className="min-h-0 min-w-0 overflow-y-auto overscroll-contain px-1 pb-1"
            onFocusCapture={() => setNow(Date.now())}
          >
            <fieldset
              disabled={saving || !!checking}
              className="min-w-0 space-y-4"
            >
              <div className="space-y-1.5">
                <Label htmlFor="settings-catalog-source-name">
                  {t("label.name")}
                </Label>
                <Input
                  id="settings-catalog-source-name"
                  className="min-h-11"
                  value={draft.name}
                  onChange={(event) => update("name", event.target.value)}
                  maxLength={120}
                  autoComplete="off"
                />
              </div>

              {editing ? (
                <p className="text-sm text-muted-foreground">
                  {t(
                    isUrlSource
                      ? "catalogSources.originUrl"
                      : "catalogSources.originUpload",
                  )}
                </p>
              ) : (
                <SingleSelectField
                  id="settings-catalog-source-origin"
                  label={t("catalogSources.columnOrigin")}
                  value={draft.origin}
                  onValueChange={(value) => {
                    if (value === "UPLOAD") {
                      onAccountsChange((current) =>
                        current.map((row) =>
                          row.fileAnalysis
                            ? { ...row, fileAnalysis: undefined }
                            : row,
                        ),
                      );
                    }
                    update("origin", value as CatalogSourceOrigin);
                  }}
                  options={[
                    { value: "URL", label: t("catalogSources.originUrl") },
                    {
                      value: "UPLOAD",
                      label: t("catalogSources.originUpload"),
                    },
                  ]}
                  triggerClassName="min-h-11"
                  disabled={saving || !!checking}
                />
              )}

              {isUrlSource ? (
                <>
                  <div className="space-y-1.5">
                    <Label htmlFor="settings-catalog-source-interval">
                      {t("catalogSources.intervalLabel")}
                    </Label>
                    <Input
                      id="settings-catalog-source-interval"
                      {...decimalInputProps}
                      className="min-h-11"
                      value={draft.intervalHours}
                      onChange={(event) =>
                        update(
                          "intervalHours",
                          sanitizeDecimal(event.target.value),
                        )
                      }
                    />
                    <p className="text-xs text-muted-foreground">
                      {t("catalogSources.intervalHelp")}
                    </p>
                  </div>
                  <CheckboxField
                    id="settings-catalog-source-enabled"
                    className="min-h-11 items-center"
                    labelClassName="flex min-h-11 items-center"
                    label={t("catalogSources.enabledLabel")}
                    checked={draft.enabled}
                    onCheckedChange={(checked) =>
                      update("enabled", checked === true)
                    }
                  />
                  <section
                    className="space-y-3 border-t border-border pt-4"
                    aria-labelledby="catalog-source-accounts-title"
                  >
                    <h3
                      id="catalog-source-accounts-title"
                      className="font-semibold"
                    >
                      {t("catalogSources.accounts.title")}
                    </h3>
                    {accounts === null ? (
                      accountsError ? (
                        <div className="space-y-2">
                          <p
                            role="alert"
                            className="text-sm text-[var(--scry-danger-text)]"
                          >
                            {accountsError}
                          </p>
                          <Button
                            type="button"
                            variant="outline"
                            className="min-h-11"
                            onClick={onRetryAccounts}
                          >
                            {t("label.retry")}
                          </Button>
                        </div>
                      ) : (
                        <p
                          role="status"
                          className="text-sm text-muted-foreground"
                        >
                          {t("label.loading")}
                        </p>
                      )
                    ) : (
                      <>
                        {accounts.map((row) => (
                          <CatalogSourceAccountCard
                            onCheck={onCheck}
                            checking={checking === row.saved?.id}
                            key={row.key}
                            row={row}
                            now={now}
                            onChange={(changed) => {
                              setNow(Date.now());
                              // File analysis may finish after other edits. Merge into the current draft.
                              onAccountsChange((current) =>
                                current.map((item) =>
                                  item.key === row.key
                                    ? { ...item, ...changed }
                                    : item,
                                ),
                              );
                            }}
                            onRemove={() => remove(row)}
                          />
                        ))}
                        <Button
                          ref={addRef}
                          type="button"
                          variant="outline"
                          disabled={atLimit}
                          className="min-h-11 w-full whitespace-normal sm:w-auto"
                          aria-describedby={
                            atLimit ? "catalog-source-account-limit" : undefined
                          }
                          onClick={add}
                        >
                          <Plus aria-hidden="true" />
                          {t("catalogSources.accounts.add")}
                        </Button>
                        <div aria-live="polite">
                          {atLimit ? (
                            <p
                              id="catalog-source-account-limit"
                              className="text-sm text-muted-foreground"
                            >
                              {t("catalogSources.refusal.accountLimitReached")}
                            </p>
                          ) : null}
                        </div>
                      </>
                    )}
                  </section>
                </>
              ) : (
                <p className="text-sm text-muted-foreground">
                  {t("catalogSources.uploadOriginHelp")}
                </p>
              )}
            </fieldset>
            <div aria-live="polite" aria-atomic="true">
              {error ? (
                <p
                  id="settings-catalog-source-editor-error"
                  className="mt-3 rounded-md border border-[var(--scry-danger-border)] bg-[var(--scry-danger-bg)] p-3 text-sm break-words text-[var(--scry-danger-text)]"
                >
                  {error}
                </p>
              ) : null}
            </div>
          </form>
        ) : null}

        <DialogFooter className="flex-row flex-wrap justify-end border-t border-border pt-3">
          <Button
            id="settings-catalog-source-cancel"
            type="button"
            variant="outline"
            className="min-h-11 whitespace-normal"
            onClick={close}
            disabled={saving || !!checking}
          >
            {t("label.cancel")}
          </Button>
          <Button
            id="settings-catalog-source-save"
            type="submit"
            form="settings-catalog-source-form"
            className="min-h-11 whitespace-normal"
            disabled={
              saving ||
              !!checking ||
              saveBlocked ||
              filePending ||
              (isUrlSource && accounts === null)
            }
          >
            {t(
              saving ? "label.saving" : editing ? "label.save" : "label.create",
            )}
          </Button>
        </DialogFooter>

        <ConfirmDialog
          open={confirmation !== null}
          title={t(
            confirmation === "discard"
              ? "settings.lifecycleRuleConfirmDiscardTitle"
              : "catalogSources.accounts.removeTitle",
          )}
          description={
            confirmation === "discard"
              ? ""
              : t("catalogSources.accounts.removeDescription")
          }
          cancelLabel={t("label.cancel")}
          confirmLabel={t(
            confirmation === "discard" ? "label.discard" : "label.remove",
          )}
          contentClassName="[&_button]:min-h-11 [&_button]:whitespace-normal"
          onConfirm={confirm}
          onCancel={() => setConfirmation(null)}
          onCloseAutoFocus={(event) => {
            const removed = removedByConfirmation.current;
            removedByConfirmation.current = false;
            if (removed && addRef.current && !addRef.current.disabled) {
              event.preventDefault();
              addRef.current.focus();
            }
          }}
        />
      </DialogContent>
    </Dialog>
  );
}
