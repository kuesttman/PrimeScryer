import * as React from "react";
import { Eye, EyeOff, Lock } from "lucide-react";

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
import type {
  CatalogSourceDraft,
  CatalogSourceOrigin,
} from "@/lib/utils/catalog-sources";

type CatalogSourceEditorDialogProps = {
  /** The form being edited, or null when the dialog is closed. */
  draft: CatalogSourceDraft | null;
  /** Whether the source being edited has a URL stored. */
  hasStoredUrl: boolean;
  saving: boolean;
  error: string | null;
  onChange: (draft: CatalogSourceDraft) => void;
  onSubmit: () => void;
  onClose: () => void;
};

type CatalogSourceUrlInputProps = {
  value: string;
  placeholder: string;
  disabled: boolean;
  onChange: (url: string) => void;
};

/**
 * The URL is a secret: it is masked unless the operator asks to see it, the
 * browser is asked not to offer saving it, and what was stored never comes back
 * from the server to fill it. The field lives only while the form is open,
 * so it is masked again every time the form opens.
 */
function CatalogSourceUrlInput({
  value,
  placeholder,
  disabled,
  onChange,
}: CatalogSourceUrlInputProps) {
  const t = useTranslate();
  const [shown, setShown] = React.useState(false);
  const toggleLabel = shown
    ? t("catalogSources.hideUrl")
    : t("catalogSources.showUrl");

  return (
    <div className="relative">
      <Input
        id="settings-catalog-source-url"
        type={shown ? "text" : "password"}
        // "new-password" keeps the browser from offering to save the URL as
        // a login; the data attributes keep password managers away, which
        // `ignorePasswordManagers` would do by forcing "off" instead.
        autoComplete="new-password"
        data-1p-ignore="true"
        data-lpignore="true"
        data-bwignore="true"
        data-form-type="other"
        data-protonpass-ignore="true"
        spellCheck={false}
        value={value}
        placeholder={placeholder}
        disabled={disabled}
        className="pr-11"
        onChange={(event) => onChange(event.target.value)}
      />
      <button
        id="settings-catalog-source-url-toggle"
        type="button"
        className="absolute inset-y-0 right-0 flex w-10 items-center justify-center text-muted-foreground transition hover:text-foreground disabled:cursor-not-allowed disabled:opacity-50"
        aria-label={toggleLabel}
        aria-pressed={shown}
        aria-controls="settings-catalog-source-url"
        title={toggleLabel}
        disabled={disabled}
        onClick={() => setShown((current) => !current)}
      >
        {shown ? (
          <EyeOff className="h-4 w-4" aria-hidden="true" />
        ) : (
          <Eye className="h-4 w-4" aria-hidden="true" />
        )}
      </button>
    </div>
  );
}

export function CatalogSourceEditorDialog({
  draft,
  hasStoredUrl,
  saving,
  error,
  onChange,
  onSubmit,
  onClose,
}: CatalogSourceEditorDialogProps) {
  const t = useTranslate();
  const editing = draft?.id != null;
  const isUrlSource = draft?.origin === "URL";

  const update = <K extends keyof CatalogSourceDraft>(
    field: K,
    value: CatalogSourceDraft[K],
  ) => {
    if (draft) onChange({ ...draft, [field]: value });
  };

  const handleSubmit = (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    onSubmit();
  };

  return (
    <Dialog
      open={draft !== null}
      onOpenChange={(open) => {
        if (!open && !saving) onClose();
      }}
    >
      <DialogContent
        id="settings-catalog-source-editor"
        className="sm:max-w-lg"
        onInteractOutside={(event) => event.preventDefault()}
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
            onSubmit={handleSubmit}
            noValidate
            className="space-y-4"
          >
            <div className="space-y-1.5">
              <Label
                className="text-[var(--scry-ink2)]"
                htmlFor="settings-catalog-source-name"
              >
                {t("label.name")}
              </Label>
              <Input
                id="settings-catalog-source-name"
                value={draft.name}
                onChange={(event) => update("name", event.target.value)}
                maxLength={120}
                autoComplete="off"
              />
            </div>

            {editing ? (
              <p className="text-sm text-[var(--scry-muted3)]">
                {draft.origin === "URL"
                  ? t("catalogSources.originUrl")
                  : t("catalogSources.originUpload")}
              </p>
            ) : (
              <SingleSelectField
                id="settings-catalog-source-origin"
                label={t("catalogSources.columnOrigin")}
                value={draft.origin}
                onValueChange={(value) =>
                  update("origin", value as CatalogSourceOrigin)
                }
                options={[
                  { value: "URL", label: t("catalogSources.originUrl") },
                  { value: "UPLOAD", label: t("catalogSources.originUpload") },
                ]}
              />
            )}

            {isUrlSource ? (
              <div className="space-y-1.5">
                <Label
                  className="text-[var(--scry-ink2)]"
                  htmlFor="settings-catalog-source-url"
                >
                  {editing
                    ? t("catalogSources.urlReplaceLabel")
                    : t("catalogSources.urlLabel")}
                </Label>
                <CatalogSourceUrlInput
                  value={draft.url}
                  placeholder={
                    editing && hasStoredUrl
                      ? t("catalogSources.urlKeepPlaceholder")
                      : "https://"
                  }
                  disabled={saving}
                  onChange={(url) => update("url", url)}
                />
                <p className="flex items-start gap-1.5 text-xs text-[var(--scry-muted3)]">
                  <Lock
                    className="mt-0.5 h-3.5 w-3.5 shrink-0"
                    aria-hidden="true"
                  />
                  <span>{t("catalogSources.urlSecretNotice")}</span>
                </p>
              </div>
            ) : (
              <p className="text-sm text-[var(--scry-muted3)]">
                {t("catalogSources.uploadOriginHelp")}
              </p>
            )}

            {isUrlSource ? (
              <>
                <div className="space-y-1.5">
                  <Label
                    className="text-[var(--scry-ink2)]"
                    htmlFor="settings-catalog-source-interval"
                  >
                    {t("catalogSources.intervalLabel")}
                  </Label>
                  <Input
                    id="settings-catalog-source-interval"
                    {...decimalInputProps}
                    value={draft.intervalHours}
                    onChange={(event) =>
                      update(
                        "intervalHours",
                        sanitizeDecimal(event.target.value),
                      )
                    }
                  />
                  <p className="text-xs text-[var(--scry-muted3)]">
                    {t("catalogSources.intervalHelp")}
                  </p>
                </div>
                <CheckboxField
                  id="settings-catalog-source-enabled"
                  label={t("catalogSources.enabledLabel")}
                  checked={draft.enabled}
                  onCheckedChange={(checked) =>
                    update("enabled", checked === true)
                  }
                />
              </>
            ) : null}

            {error ? (
              <p
                id="settings-catalog-source-editor-error"
                role="alert"
                className="rounded-[10px] border border-[var(--scry-danger-border)] bg-[var(--scry-danger-bg)] p-3 text-sm text-[var(--scry-danger-text)]"
              >
                {error}
              </p>
            ) : null}

            <DialogFooter>
              <Button
                id="settings-catalog-source-cancel"
                type="button"
                variant="outline"
                onClick={onClose}
                disabled={saving}
              >
                {t("label.cancel")}
              </Button>
              <Button
                id="settings-catalog-source-save"
                type="submit"
                disabled={saving}
              >
                {saving
                  ? t("label.saving")
                  : editing
                    ? t("label.save")
                    : t("label.create")}
              </Button>
            </DialogFooter>
          </form>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
