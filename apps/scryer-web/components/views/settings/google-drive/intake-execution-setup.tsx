import * as React from "react";
import { useClient } from "urql";

import { DecisionTag } from "@/components/common/decision-tag";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useTranslate } from "@/lib/context/translate-context";
import { graphQlErrorExtension } from "@/lib/graphql/error-message";
import {
  intakeLibraryDriveBindingsQuery,
  setIntakeDiscardPathMutation,
  setIntakeLibraryDriveBindingMutation,
} from "@/lib/graphql/intake";
import { settleDriveAction, type DriveRoot } from "@/lib/utils/drive";

import { DriveFolderPickerDialog } from "./drive-folder-picker-dialog";
import {
  IntakeExecutionError,
  IntakeExecutionPager,
  formatIntakeCount,
  intakeActionClass,
  intakeNetwork,
  isExecutionVersionChanged,
  useIntakeExecutionPage,
} from "./intake-execution-parts";
import { executionErrorMessage } from "@/lib/utils/intake-execution-review";

export type DiscardPath = { path: string; version: number };
export type LibraryBindingSummary = {
  total: number;
  ready: number;
  pending: number;
};
export type IntakeExecutionSetupHandle = { open: () => void };
type Binding = {
  libraryRootId: string;
  path: string;
  state: keyof typeof bindingTags;
  version: number;
  matchedSampleCount: number | null;
};

const bindingTags = {
  FOLDER: { key: "intake.archive.proved", symbol: "link", tone: "accent" },
  OUTSIDE_DRIVE: {
    key: "intake.archive.outside",
    symbol: "move",
    tone: "neutral",
  },
  OUTSIDE_DRIVE_SPARSE: {
    key: "intake.archive.outsideSparse",
    symbol: "move",
    tone: "neutral",
  },
  FOLDER_PROTECTION_ONLY: {
    key: "intake.archive.protectionOnly",
    symbol: "folder",
    tone: "info",
  },
  REPROOF_REQUIRED: {
    key: "intake.archive.reproof",
    symbol: "alert",
    tone: "warning",
  },
  MISSING: {
    key: "intake.archive.missingBinding",
    symbol: "dash",
    tone: "warning",
  },
} as const;

export function IntakeExecutionSetup({
  ref,
  drive,
  summary,
  summaryError,
  refreshSummary,
  writeEnabled,
  discard,
  discardError,
  refreshDiscard,
  onDiscard,
  onChange,
}: {
  ref: React.Ref<IntakeExecutionSetupHandle>;
  drive: DriveRoot;
  summary?: LibraryBindingSummary;
  summaryError?: unknown;
  refreshSummary: () => void;
  writeEnabled: boolean;
  discard?: DiscardPath;
  discardError?: unknown;
  refreshDiscard: () => void;
  onDiscard: (path: DiscardPath) => void;
  onChange: () => void;
}) {
  const t = useTranslate();
  const client = useClient();
  const pathId = React.useId();
  const summaryHeading = React.useRef<HTMLElement>(null);
  React.useImperativeHandle(
    ref,
    () => ({
      open: () => {
        setOpened(true);
        // Focus also scrolls the section into view.
        summaryHeading.current?.focus();
      },
    }),
    [],
  );
  const [opened, setOpened] = React.useState<boolean | null>(null);
  const [path, setPath] = React.useState<string | null>(null);
  const [picker, setPicker] = React.useState<Binding | null>(null);
  const [saving, setSaving] = React.useState(false);
  const lock = React.useRef(false);
  const [notice, setNotice] = React.useState<string | null>(null);
  const [failure, setFailure] = React.useState<{
    area: "path" | "binding";
    error: unknown;
  } | null>(null);
  const listing = useIntakeExecutionPage<Binding>(
    intakeLibraryDriveBindingsQuery,
    { driveId: drive.driveId },
  );
  const missing = (summary?.pending ?? 0) > 0;
  const unconfirmedPath = discard && (!discard.path || discard.version === 0);
  const ready = Boolean(
    writeEnabled &&
    discard &&
    !unconfirmedPath &&
    summary &&
    !missing &&
    !discardError,
  );
  if (
    opened === null &&
    (summary || summaryError) &&
    (discard || discardError)
  ) {
    setOpened(!ready);
  }
  const value = path ?? discard?.path ?? "";
  const canSavePath =
    discard &&
    value.trim() &&
    (unconfirmedPath || value.trim() !== discard.path);
  const sampleCount = graphQlErrorExtension(
    failure?.error,
    "VALIDATION_ERROR",
    "sampleCount",
  );
  const matchedCount = graphQlErrorExtension(
    failure?.error,
    "VALIDATION_ERROR",
    "matchedCount",
  );

  async function savePath(event: React.FormEvent) {
    event.preventDefault();
    if (lock.current || !discard || !canSavePath) return;
    lock.current = true;
    setSaving(true);
    setFailure(null);
    setNotice(null);
    const result = await settleDriveAction<DiscardPath>(
      () =>
        client
          .mutation(setIntakeDiscardPathMutation, {
            driveId: drive.driveId,
            path: value.trim(),
            expectedVersion: discard.version,
          })
          .toPromise(),
      "discard",
    );
    lock.current = false;
    setSaving(false);
    if (result.ok) {
      setPath(null);
      onDiscard(result.value);
      onChange();
      setNotice("setup.saved");
    } else {
      setFailure({ area: "path", error: result.error });
      if (isExecutionVersionChanged(result.error)) {
        setPath(null);
        refreshDiscard();
        listing.reload(intakeNetwork);
        refreshSummary();
        onChange();
      }
    }
  }

  async function saveBinding(binding: Binding, folderId: string | null) {
    if (lock.current) return;
    lock.current = true;
    setSaving(true);
    setFailure(null);
    setNotice(null);
    const result = await settleDriveAction<Binding>(
      () =>
        client
          .mutation(setIntakeLibraryDriveBindingMutation, {
            driveId: drive.driveId,
            libraryRootId: binding.libraryRootId,
            expectedVersion: binding.version,
            folderId,
            outsideDrive: folderId === null,
          })
          .toPromise(),
      "binding",
    );
    lock.current = false;
    setSaving(false);
    if (result.ok) {
      if (folderId === null) summaryHeading.current?.focus();
      setPicker(null);
      onChange();
      setNotice("setup.saved");
      listing.reload(intakeNetwork);
      refreshSummary();
    } else {
      setFailure({ area: "binding", error: result.error });
      if (isExecutionVersionChanged(result.error)) {
        setPicker(null);
        refreshDiscard();
        listing.reload(intakeNetwork);
        refreshSummary();
        onChange();
      }
    }
  }

  function bindingError() {
    if (failure?.area !== "binding") return null;
    const message = executionErrorMessage(
      failure.error,
      t,
      "drive.actionFailed",
    );
    return sampleCount !== null && matchedCount !== null
      ? [
          message,
          t("intake.archive.sample", {
            matched: matchedCount,
            total: sampleCount,
          }),
        ].join(" ")
      : message;
  }

  return (
    <details
      open={opened ?? false}
      onToggle={(event) => {
        if (event.currentTarget.open !== (opened ?? false))
          setOpened(event.currentTarget.open);
      }}
      className="min-w-0 rounded-md border"
    >
      <summary
        ref={summaryHeading}
        className="cursor-pointer rounded-md p-3 font-medium focus-visible:ring-2 focus-visible:ring-ring"
      >
        {t("intake.archive.setup")}
        {summary ? (
          <span className="ms-2 text-sm font-normal text-muted-foreground">
            {t("intake.archive.bindingReadiness", {
              ready: formatIntakeCount(summary.ready),
              total: formatIntakeCount(summary.total),
            })}
          </span>
        ) : null}
      </summary>
      <div className="min-w-0 space-y-3 border-t p-3 text-sm">
        {missing || unconfirmedPath ? (
          <p role="status" className="text-[var(--scry-warning-text)]">
            {t("intake.archive.setupRequired")}
          </p>
        ) : null}
        {!writeEnabled ? (
          <p role="status" className="text-[var(--scry-warning-text)]">
            {t("intake.archive.writeHelp", {
              accounts: t("drive.accounts.title"),
              action: t("drive.write.enable"),
            })}
          </p>
        ) : null}
        {summaryError ? (
          <IntakeExecutionError error={summaryError} retry={refreshSummary} />
        ) : null}
        {discardError ? (
          <IntakeExecutionError error={discardError} retry={refreshDiscard} />
        ) : null}
        <form onSubmit={(event) => void savePath(event)} className="space-y-2">
          <label htmlFor={pathId} className="font-medium">
            {t("intake.archive.discardPath")}
          </label>
          <div className="flex flex-wrap items-center gap-2">
            <Input
              id={pathId}
              value={value}
              onChange={(event) => setPath(event.target.value)}
              disabled={!discard || saving}
              className="min-w-0 flex-1"
            />
            <Button
              type="submit"
              variant="outline"
              size="sm"
              className={intakeActionClass}
              disabled={!canSavePath || saving}
            >
              {t("label.save")}
            </Button>
          </div>
          {failure?.area === "path" ? (
            <IntakeExecutionError error={failure.error} mutation />
          ) : null}
        </form>
        <h6 className="font-medium">{t("intake.archive.libraryFolders")}</h6>
        {listing.pending ? <p role="status">{t("label.loading")}</p> : null}
        {listing.error ? (
          <IntakeExecutionError
            error={listing.error}
            retry={() => listing.reload(intakeNetwork)}
          />
        ) : null}
        {listing.page?.items.length === 0 ? <p>{t("label.none")}</p> : null}
        {failure?.area === "binding" && !picker ? (
          <p
            role="alert"
            className="wrap-anywhere text-[var(--scry-danger-text)]"
          >
            {bindingError()}
          </p>
        ) : null}
        {notice ? <p role="status">{t(notice)}</p> : null}
        {saving ? <p role="status">{t("label.saving")}</p> : null}
        <ul className="space-y-2" aria-busy={listing.pending || saving}>
          {listing.page?.items.map((binding) => {
            const tag = bindingTags[binding.state];
            return (
              <li
                key={binding.libraryRootId}
                className="space-y-2 rounded-md border p-2"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <span dir="auto" className="min-w-0 wrap-anywhere">
                    {binding.path}
                  </span>
                  <DecisionTag
                    label={t(tag.key)}
                    symbol={tag.symbol}
                    tone={tag.tone}
                  />
                </div>
                {binding.state === "OUTSIDE_DRIVE_SPARSE" ? (
                  <p className="text-muted-foreground">
                    {t("intake.archive.outsideSparseHelp")}
                  </p>
                ) : null}
                {binding.matchedSampleCount !== null ? (
                  <p className="text-muted-foreground">
                    {t("intake.archive.matchedSample", {
                      count: formatIntakeCount(binding.matchedSampleCount),
                    })}
                  </p>
                ) : null}
                <div className="flex flex-wrap gap-2">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    className={intakeActionClass}
                    disabled={saving || listing.pending}
                    onClick={() => {
                      setFailure(null);
                      setPicker(binding);
                    }}
                  >
                    {t("drive.roots.add")}
                  </Button>
                  {binding.state !== "OUTSIDE_DRIVE" &&
                  binding.state !== "OUTSIDE_DRIVE_SPARSE" ? (
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className={intakeActionClass}
                      disabled={saving || listing.pending}
                      onClick={() => void saveBinding(binding, null)}
                    >
                      {t("intake.archive.markOutside")}
                    </Button>
                  ) : null}
                </div>
              </li>
            );
          })}
        </ul>
        <IntakeExecutionPager listing={listing} disabled={saving} />
        {picker ? (
          <DriveFolderPickerDialog
            initialPath={[{ id: drive.driveId, name: drive.driveName }]}
            scope={{
              driveId: drive.driveId,
              title: t("drive.roots.add"),
              description: t("intake.archive.libraryFolders"),
            }}
            saving={saving}
            error={bindingError()}
            onChoose={(_, id) => void saveBinding(picker, id)}
            onRevoked={() => setPicker(null)}
            onClose={() => {
              setFailure(null);
              setPicker(null);
            }}
          />
        ) : null}
      </div>
    </details>
  );
}
