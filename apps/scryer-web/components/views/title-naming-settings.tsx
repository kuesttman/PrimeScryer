import * as React from "react";
import { useClient, useQuery } from "urql";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useTranslate } from "@/lib/context/translate-context";
import {
  fixTitleNamingNameFromFolderMutation,
  setTitleNamingNameMutation,
} from "@/lib/graphql/mutations";
import { titleNamingNameQuery } from "@/lib/graphql/queries";
import { libraryRenameErrorMessage } from "@/lib/utils/library-rename-error-message";
import { TABLE_FRAME_CLASS } from "@/lib/utils/panel-styles";
import {
  shouldShowTitleNamingNotice,
  titleNamingRequest,
  type TitleNamingAction,
} from "@/lib/utils/title-naming";

type NamingChoice = { namingName: string | null };
const ACTION_CLASS = "h-auto min-h-8 max-w-full whitespace-normal";

export function TitleNamingSettings({
  title,
  onChanged,
}: {
  title: { id: string; name: string; facet: string; renameEnabled?: boolean };
  onChanged?: () => void;
}) {
  const t = useTranslate();
  const client = useClient();
  const fieldId = React.useId();
  const inputRef = React.useRef<HTMLInputElement>(null);
  const [{ data, fetching, error: loadError }, retry] = useQuery<{
    title: NamingChoice | null;
  }>({
    query: titleNamingNameQuery,
    variables: { id: title.id },
    requestPolicy: "network-only",
  });
  const [saved, setSaved] = React.useState<NamingChoice | null>(null);
  const [draft, setDraft] = React.useState<string | null>(null);
  const [kept, setKept] = React.useState<{
    name: string;
    namingName: string;
  } | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [saveError, setSaveError] = React.useState<string | null>(null);

  const choice = saved ?? data?.title;
  const namingName = choice?.namingName ?? null;
  const value = draft ?? namingName ?? title.name;
  const fallback = t("status.apiError");
  const disabled = title.renameEnabled === false || saving;
  const showDifference = shouldShowTitleNamingNotice(
    { name: title.name, namingName },
    kept,
  );

  async function choose(action: TitleNamingAction) {
    if (!choice || saving) return;
    const request = titleNamingRequest({ ...title, namingName }, action);
    setSaveError(null);
    if (request === null) {
      if (namingName !== null) setKept({ name: title.name, namingName });
      inputRef.current?.focus();
      return;
    }
    if (disabled) return;

    inputRef.current?.focus();
    setSaving(true);
    try {
      let nextName: string | null;
      if (request.kind === "set") {
        const { data, error } = await client
          .mutation<{ setTitleNamingName: string | null }>(
            setTitleNamingNameMutation,
            request.variables,
          )
          .toPromise();
        if (error) throw error;
        if (data?.setTitleNamingName === undefined) throw new Error(fallback);
        nextName = data.setTitleNamingName;
      } else {
        const { data, error } = await client
          .mutation<{
            fixTitleNamingNamesFromFolders: {
              chosenName: string | null;
              reasonCode: string | null;
            }[];
          }>(fixTitleNamingNameFromFolderMutation, request.variables)
          .toPromise();
        if (error) throw error;
        const result = data?.fixTitleNamingNamesFromFolders?.[0];
        if (result?.chosenName == null || result.reasonCode) {
          setSaveError(
            libraryRenameErrorMessage(null, t, fallback, result?.reasonCode),
          );
          return;
        }
        nextName = result.chosenName;
      }
      setSaved({ namingName: nextName });
      setDraft(null);
      setKept(null);
      onChanged?.();
    } catch (error) {
      setSaveError(libraryRenameErrorMessage(error, t, fallback));
    } finally {
      setSaving(false);
    }
  }

  return (
    <section
      aria-labelledby={`${fieldId}-heading`}
      className={`${TABLE_FRAME_CLASS} mb-3 min-w-0 space-y-3 px-4 py-3 sm:px-5`}
    >
      <h3
        id={`${fieldId}-heading`}
        className="text-sm font-medium text-foreground"
      >
        {t("title.naming.label")}
      </h3>
      {fetching ? (
        <p role="status" className="text-sm text-muted-foreground">
          {t("label.loading")}
        </p>
      ) : loadError || !choice ? (
        <div className="flex flex-wrap items-center gap-2">
          <p role="alert" className="text-sm text-[var(--scry-danger-text)]">
            {libraryRenameErrorMessage(loadError, t, fallback)}
          </p>
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => retry({ requestPolicy: "network-only" })}
          >
            {t("label.retry")}
          </Button>
        </div>
      ) : (
        <>
          <dl className="grid min-w-0 gap-2 text-sm sm:grid-cols-2">
            <div className="min-w-0">
              <dt className="text-xs text-muted-foreground">
                {t("title.naming.source")}
              </dt>
              <dd className="break-words">{title.name}</dd>
            </div>
            <div className="min-w-0">
              <dt className="text-xs text-muted-foreground">
                {t("title.naming.fixed")}
              </dt>
              <dd className="break-words">{namingName ?? t("label.none")}</dd>
            </div>
          </dl>
          <p id={`${fieldId}-help`} className="text-xs text-muted-foreground">
            {t("title.naming.help")}
          </p>
          <form
            className="flex min-w-0 flex-wrap items-center gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              if (value.trim() && value !== namingName)
                void choose({ kind: "save", name: value });
            }}
          >
            <Input
              ref={inputRef}
              id={fieldId}
              className="min-w-0 flex-[1_1_14rem]"
              aria-labelledby={`${fieldId}-heading`}
              aria-describedby={`${fieldId}-help`}
              value={value}
              readOnly={disabled}
              onChange={(event) => setDraft(event.currentTarget.value)}
            />
            <Button
              size="sm"
              type="submit"
              disabled={disabled || !value.trim() || value === namingName}
            >
              {t("label.save")}
            </Button>
            <Button
              type="button"
              variant="outline"
              size="sm"
              className={ACTION_CLASS}
              disabled={disabled}
              onClick={() =>
                void choose({ kind: namingName === null ? "keep" : "follow" })
              }
            >
              {namingName === null
                ? t("title.naming.fromFolder")
                : t("title.naming.follow")}
            </Button>
          </form>
          {showDifference ? (
            <div className="space-y-2 rounded-md border border-[var(--scry-warning-border)] bg-[var(--scry-warning-bg)] p-3 text-sm text-[var(--scry-warning-text)]">
              {/* The warning colour alone falls short of AA on its own tint. */}
              <p className="text-foreground dark:text-[var(--scry-warning-text)]">
                {t("title.naming.difference")}
              </p>
              <div className="flex flex-wrap gap-2">
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className={ACTION_CLASS}
                  disabled={saving}
                  onClick={() => void choose({ kind: "keep" })}
                >
                  {t("title.naming.keep")}
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className={ACTION_CLASS}
                  disabled={disabled}
                  onClick={() => void choose({ kind: "adopt" })}
                >
                  {t("title.naming.adopt")}
                </Button>
              </div>
            </div>
          ) : null}
          {title.renameEnabled === false ? (
            <p className="text-xs text-muted-foreground">
              {t("error.reason.LIBRARY_RENAMER_DISABLED")}
            </p>
          ) : null}
          <p
            role="status"
            className={saving ? "text-sm text-muted-foreground" : "sr-only"}
          >
            {saving ? t("label.saving") : null}
          </p>
          {saveError ? (
            <p role="alert" className="text-sm text-[var(--scry-danger-text)]">
              {saveError}
            </p>
          ) : null}
        </>
      )}
    </section>
  );
}
