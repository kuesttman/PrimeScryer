import * as React from "react";
import { ChevronRight, Folder, HardDrive } from "lucide-react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useTranslate } from "@/lib/context/translate-context";
import { userFacingGraphQlErrorMessage } from "@/lib/graphql/error-message";
import { useDriveFolderPages } from "@/lib/hooks/use-drive-folder-pages";
import { isDriveOAuthRevoked } from "@/lib/utils/drive-error-message";
import type { DriveEntry } from "@/lib/utils/drive";
import { cn } from "@/lib/utils";

import { MUTED_TEXT_CLASS } from "./panel-classes";

/** A place in the picker: a shared drive's top folder or a folder in it. */
export type DrivePlace = { id: string; name: string };

type DriveFolderPickerDialogProps = {
  /** Where to start: empty for the list of shared drives. */
  initialPath: DrivePlace[];
  scope?: {
    driveId: string;
    title: string;
    description: string;
    within?: DrivePlace;
  };
  saving: boolean;
  error: string | null;
  onChoose: (
    driveId: string,
    folderId: string,
    name: string,
    folderPath: string | null,
  ) => void;
  onRevoked: () => void;
  onClose: () => void;
};

function PlaceEntries({
  parentId,
  takeFocus,
  onOpen,
  onRevoked,
}: {
  parentId: string | null;
  /** Whether the entry just followed left the page, and the focus with it. */
  takeFocus: boolean;
  onOpen: (entry: DriveEntry) => void;
  onRevoked: () => void;
}) {
  const t = useTranslate();
  const { items, nextPageToken, loading, failed, error, loadMore, retry } =
    useDriveFolderPages(parentId);
  React.useEffect(() => {
    if (isDriveOAuthRevoked(error)) onRevoked();
  }, [error, onRevoked]);
  const Icon = parentId === null ? HardDrive : Folder;
  const listRef = React.useRef<HTMLDivElement>(null);
  // Where the focus goes once the page asked for has answered.
  const focusFrom = React.useRef<number | null>(null);

  React.useEffect(() => {
    if (takeFocus) listRef.current?.focus();
  }, [takeFocus]);

  React.useEffect(() => {
    const from = focusFrom.current;
    if (loading || from === null) return;
    focusFrom.current = null;
    // Whoever moved on while the page loaded keeps the focus where it is.
    if (document.activeElement !== listRef.current) return;
    const entry =
      listRef.current?.querySelectorAll<HTMLButtonElement>("li button")[from];
    entry?.focus();
  }, [loading]);

  // The button pressed goes away while the page loads.
  const ask = (next: () => void) => {
    focusFrom.current = items.length;
    listRef.current?.focus();
    next();
  };

  return (
    <div
      ref={listRef}
      id="settings-drive-picker-entries"
      role="group"
      aria-label={t("drive.picker.location")}
      aria-busy={loading}
      tabIndex={-1}
      className="h-[min(20rem,45dvh)] overflow-y-auto overscroll-contain rounded-[10px] border border-[var(--scry-border3)] bg-[var(--scry-inset)] focus-visible:outline-2 focus-visible:outline-ring"
    >
      <ul className="divide-y divide-[var(--scry-border3)]">
        {items.map((entry) => (
          <li key={entry.id}>
            {/* Kept focusable when it cannot open, so the reason is heard. */}
            <button
              type="button"
              aria-disabled={!entry.abilities.read}
              onClick={() => (entry.abilities.read ? onOpen(entry) : undefined)}
              className="flex w-full items-center gap-3 px-3 py-2.5 text-left hover:bg-[var(--scry-rowHover)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring aria-disabled:cursor-not-allowed aria-disabled:opacity-60"
            >
              <Icon
                aria-hidden="true"
                className="h-4 w-4 shrink-0 text-[var(--scry-accent-text)]"
              />
              <span className="min-w-0 flex-1 break-words">
                {entry.name}
                {entry.abilities.read ? null : (
                  <span className={cn("block text-xs", MUTED_TEXT_CLASS)}>
                    {t("error.reason.DRIVE_FOLDER_NOT_LISTABLE")}
                  </span>
                )}
              </span>
              <ChevronRight
                aria-hidden="true"
                className={cn("h-4 w-4 shrink-0", MUTED_TEXT_CLASS)}
              />
            </button>
          </li>
        ))}
      </ul>
      <div aria-live="polite">
        {failed ? (
          <div role="alert" className="space-y-2 p-3">
            <p className="text-[var(--scry-danger-text)]">
              {userFacingGraphQlErrorMessage(
                error,
                t("drive.picker.loadError"),
                t,
              )}
            </p>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => ask(retry)}
            >
              {t("label.retry")}
            </Button>
          </div>
        ) : loading ? (
          <p className={cn("p-3", MUTED_TEXT_CLASS)}>{t("label.loading")}</p>
        ) : items.length === 0 && !nextPageToken ? (
          <p className={cn("p-3", MUTED_TEXT_CLASS)}>
            {parentId === null
              ? t("drive.picker.noDrives")
              : t("drive.picker.noFolders")}
          </p>
        ) : nextPageToken ? (
          <div className="flex justify-center p-2">
            <Button
              id="settings-drive-picker-more"
              type="button"
              variant="secondary"
              size="sm"
              onClick={() => ask(loadMore)}
            >
              {t("drive.picker.loadMore")}
            </Button>
          </div>
        ) : null}
      </div>
    </div>
  );
}

export function DriveFolderPickerDialog({
  initialPath,
  scope,
  saving,
  error,
  onChoose,
  onRevoked,
  onClose,
}: DriveFolderPickerDialogProps) {
  const t = useTranslate();
  const [path, setPath] = React.useState(initialPath);
  const current = path.at(-1) ?? null;
  const within = scope?.within;
  const canChoose =
    current !== null &&
    (!within || path.some((place) => place.id === within.id));
  const [navigated, setNavigated] = React.useState(false);
  // What opened the picker, to give the focus back to it on close.
  const [opener] = React.useState(() => document.activeElement);
  const crumbClass =
    "max-w-full truncate rounded-sm underline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-ring aria-[current=location]:font-semibold aria-[current=location]:text-[var(--scry-ink2)]";

  return (
    // While saving it stays open, so the answer is shown where it was asked.
    <Dialog
      open
      onOpenChange={(open) => (open || saving ? undefined : onClose())}
    >
      <DialogContent
        id="settings-drive-picker"
        showCloseButton={!saving}
        onCloseAutoFocus={(event) => {
          if (opener instanceof HTMLElement && opener.isConnected) {
            event.preventDefault();
            opener.focus();
          }
        }}
        className="max-h-[calc(100dvh-2rem)] grid-cols-[minmax(0,1fr)] overflow-y-auto p-4 text-sm sm:max-w-xl sm:p-6"
      >
        <DialogHeader>
          <DialogTitle>{scope?.title ?? t("drive.picker.title")}</DialogTitle>
          <DialogDescription>
            {scope?.description ?? t("drive.picker.help")}
          </DialogDescription>
        </DialogHeader>
        <nav aria-label={t("drive.picker.location")}>
          <ol
            className={cn(
              "flex flex-wrap items-center gap-1",
              MUTED_TEXT_CLASS,
            )}
          >
            {!scope ? (
              <li>
                <button
                  type="button"
                  className={crumbClass}
                  aria-current={path.length === 0 ? "location" : undefined}
                  onClick={() => {
                    // The crumb stays on screen, and the focus with it.
                    setNavigated(false);
                    setPath([]);
                  }}
                >
                  {t("drive.picker.sharedDrives")}
                </button>
              </li>
            ) : null}
            {path.map((place, index) => (
              <li key={place.id} className="flex min-w-0 items-center gap-1">
                {!scope || index > 0 ? (
                  <ChevronRight
                    aria-hidden="true"
                    className="h-3 w-3 shrink-0"
                  />
                ) : null}
                <button
                  type="button"
                  className={crumbClass}
                  aria-current={
                    index === path.length - 1 ? "location" : undefined
                  }
                  onClick={() => {
                    setNavigated(false);
                    setPath(path.slice(0, index + 1));
                  }}
                >
                  {place.name}
                </button>
              </li>
            ))}
          </ol>
        </nav>
        {/* Keyed by place, so one place never shows another's entries. */}
        <PlaceEntries
          key={current?.id ?? ""}
          parentId={current?.id ?? null}
          takeFocus={navigated}
          onRevoked={onRevoked}
          onOpen={(entry) => {
            setNavigated(true);
            setPath([...path, { id: entry.id, name: entry.name }]);
          }}
        />
        {error ? (
          <p role="alert" className="text-[var(--scry-danger-text)]">
            {error}
          </p>
        ) : null}
        <DialogFooter className="gap-2">
          <Button
            id="settings-drive-picker-cancel"
            type="button"
            variant="secondary"
            disabled={saving}
            onClick={onClose}
          >
            {t("label.cancel")}
          </Button>
          <Button
            id="settings-drive-picker-choose"
            type="button"
            className="h-auto max-w-full whitespace-normal"
            disabled={!canChoose || saving}
            onClick={() => {
              if (!current || !canChoose) return;
              const parts = path.slice(1).map((place) => place.name);
              const folderPath = parts.join("/");
              onChoose(
                scope?.driveId ?? path[0].id,
                current.id,
                current.name,
                parts.every(
                  (name) =>
                    name &&
                    !/[/\p{Cc}]/u.test(name) &&
                    name !== "." &&
                    name !== "..",
                ) && new TextEncoder().encode(folderPath).length <= 4096
                  ? folderPath
                  : null,
              );
            }}
          >
            {current && canChoose
              ? t("drive.picker.choose", { folder: current.name })
              : current && within
                ? t("drive.picker.openWithin", { folder: within.name })
                : t("drive.picker.chooseNone")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
