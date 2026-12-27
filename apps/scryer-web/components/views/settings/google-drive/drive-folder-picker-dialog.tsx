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
import { useDriveFolderPages } from "@/lib/hooks/use-drive-folder-pages";
import type { DriveEntry } from "@/lib/utils/drive";
import { cn } from "@/lib/utils";

import { MUTED_TEXT_CLASS } from "./panel-classes";

/** A place in the picker: a shared drive's top folder or a folder in it. */
export type DrivePlace = { id: string; name: string };

type DriveFolderPickerDialogProps = {
  /** Where to start: empty for the list of shared drives. */
  initialPath: DrivePlace[];
  saving: boolean;
  error: string | null;
  onChoose: (driveId: string, folderId: string) => void;
  onClose: () => void;
};

function PlaceEntries({
  parentId,
  onOpen,
}: {
  parentId: string | null;
  onOpen: (entry: DriveEntry) => void;
}) {
  const t = useTranslate();
  const { items, nextPageToken, loading, error, loadMore, retry } =
    useDriveFolderPages(parentId);
  const Icon = parentId === null ? HardDrive : Folder;
  return (
    <div className="h-[min(20rem,45dvh)] overflow-y-auto overscroll-contain rounded-[10px] border border-[var(--scry-border3)] bg-[var(--scry-inset)]">
      <ul className="divide-y divide-[var(--scry-border3)]">
        {items.map((entry) => (
          <li key={entry.id}>
            <button
              type="button"
              disabled={!entry.abilities.read}
              onClick={() => onOpen(entry)}
              className="flex w-full items-center gap-3 px-3 py-2.5 text-left hover:bg-[var(--scry-rowHover)] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring disabled:cursor-not-allowed disabled:opacity-60"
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
        {error ? (
          <div role="alert" className="space-y-2 p-3">
            <p className="text-[var(--scry-danger-text)]">{error}</p>
            <Button type="button" variant="outline" size="sm" onClick={retry}>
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
              onClick={loadMore}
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
  saving,
  error,
  onChoose,
  onClose,
}: DriveFolderPickerDialogProps) {
  const t = useTranslate();
  const [path, setPath] = React.useState(initialPath);
  const current = path.at(-1) ?? null;
  // What opened the picker, to give the focus back to it on close.
  const [opener] = React.useState(() => document.activeElement);
  const crumbClass =
    "max-w-full truncate rounded-sm underline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-ring aria-[current=location]:font-semibold aria-[current=location]:text-[var(--scry-ink2)]";

  return (
    <Dialog open onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogContent
        id="settings-drive-picker"
        onCloseAutoFocus={(event) => {
          if (opener instanceof HTMLElement && opener.isConnected) {
            event.preventDefault();
            opener.focus();
          }
        }}
        className="max-h-[calc(100dvh-2rem)] grid-cols-[minmax(0,1fr)] overflow-y-auto p-4 text-sm sm:max-w-xl sm:p-6"
      >
        <DialogHeader>
          <DialogTitle>{t("drive.picker.title")}</DialogTitle>
          <DialogDescription>{t("drive.picker.help")}</DialogDescription>
        </DialogHeader>
        <nav aria-label={t("drive.picker.location")}>
          <ol
            className={cn(
              "flex flex-wrap items-center gap-1",
              MUTED_TEXT_CLASS,
            )}
          >
            <li>
              <button
                type="button"
                className={crumbClass}
                aria-current={path.length === 0 ? "location" : undefined}
                onClick={() => setPath([])}
              >
                {t("drive.picker.sharedDrives")}
              </button>
            </li>
            {path.map((place, index) => (
              <li key={place.id} className="flex min-w-0 items-center gap-1">
                <ChevronRight aria-hidden="true" className="h-3 w-3 shrink-0" />
                <button
                  type="button"
                  className={crumbClass}
                  aria-current={
                    index === path.length - 1 ? "location" : undefined
                  }
                  onClick={() => setPath(path.slice(0, index + 1))}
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
          onOpen={(entry) =>
            setPath([...path, { id: entry.id, name: entry.name }])
          }
        />
        {error ? (
          <p role="alert" className="text-[var(--scry-danger-text)]">
            {error}
          </p>
        ) : null}
        <DialogFooter className="gap-2">
          <Button type="button" variant="secondary" onClick={onClose}>
            {t("label.cancel")}
          </Button>
          <Button
            id="settings-drive-picker-choose"
            type="button"
            className="h-auto max-w-full whitespace-normal"
            disabled={current === null || saving}
            onClick={() => current && onChoose(path[0].id, current.id)}
          >
            {current
              ? t("drive.picker.choose", { folder: current.name })
              : t("drive.picker.chooseNone")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
