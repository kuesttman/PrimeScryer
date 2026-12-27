import { Folder, FolderPlus } from "lucide-react";

import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import type { DriveRoot } from "@/lib/utils/drive";
import { selectorId } from "@/lib/utils/dom-ids";
import { cn } from "@/lib/utils";

import {
  MUTED_TEXT_CLASS,
  PANEL_CLASS,
  PANEL_HEADER_CLASS,
  PANEL_HELP_CLASS,
  PANEL_TITLE_CLASS,
} from "./panel-classes";

type DriveRootsPanelProps = {
  roots: DriveRoot[];
  onAdd: () => void;
  onChange: (root: DriveRoot) => void;
  onRemove: (root: DriveRoot) => void;
};

export function DriveRootsPanel({
  roots,
  onAdd,
  onChange,
  onRemove,
}: DriveRootsPanelProps) {
  const t = useTranslate();
  return (
    <section
      className={PANEL_CLASS}
      aria-labelledby="settings-drive-roots-title"
    >
      <div
        className={cn(
          PANEL_HEADER_CLASS,
          "flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between",
        )}
      >
        <div className="min-w-0">
          <h2 id="settings-drive-roots-title" className={PANEL_TITLE_CLASS}>
            {t("drive.roots.title")}
          </h2>
          <p className={PANEL_HELP_CLASS}>{t("drive.roots.help")}</p>
        </div>
        <Button
          id="settings-drive-root-add"
          type="button"
          size="sm"
          className="shrink-0"
          onClick={onAdd}
        >
          <FolderPlus aria-hidden="true" className="h-4 w-4" />
          {t("drive.roots.add")}
        </Button>
      </div>
      {roots.length === 0 ? (
        <p
          id="settings-drive-roots-empty"
          className={cn("p-4", MUTED_TEXT_CLASS)}
        >
          {t("drive.roots.empty")}
        </p>
      ) : (
        <ul className="divide-y divide-[var(--scry-border3)]">
          {roots.map((root) => (
            <li
              key={root.driveId}
              id={selectorId("settings-drive-root-row", root.driveId)}
              className="flex flex-col gap-2 px-4 py-3 sm:flex-row sm:items-center sm:justify-between"
            >
              <div className="flex min-w-0 items-start gap-3">
                <Folder
                  aria-hidden="true"
                  className="mt-0.5 h-4 w-4 shrink-0 text-[var(--scry-accent-text)]"
                />
                <div className="min-w-0 break-words">
                  <div className="font-medium text-[var(--scry-ink2)]">
                    {root.folderName}
                  </div>
                  <div className={cn("text-[12.5px]", MUTED_TEXT_CLASS)}>
                    {t("drive.roots.inDrive", { drive: root.driveName })}
                  </div>
                </div>
              </div>
              <div className="flex gap-2">
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  aria-label={`${t("drive.roots.change")}: ${root.driveName}`}
                  onClick={() => onChange(root)}
                >
                  {t("drive.roots.change")}
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="text-[var(--scry-danger-text)]"
                  aria-label={`${t("drive.accounts.remove")}: ${root.driveName}`}
                  onClick={() => onRemove(root)}
                >
                  {t("drive.accounts.remove")}
                </Button>
              </div>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
