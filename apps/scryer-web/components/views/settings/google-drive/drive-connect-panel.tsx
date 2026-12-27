import * as React from "react";
import { CheckCircle2, CopyCheck, Upload, XCircle } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import type { DriveUploadRow } from "@/lib/utils/drive";
import { driveReasonText } from "@/lib/utils/drive-error-message";
import { cn } from "@/lib/utils";

import {
  MUTED_TEXT_CLASS,
  PANEL_CLASS,
  PANEL_HEADER_CLASS,
  PANEL_HELP_CLASS,
  PANEL_TITLE_CLASS,
} from "./panel-classes";

const GUIDE_STEPS = [1, 2, 3] as const;

type DriveConnectPanelProps = {
  /** Whether no account is connected yet, which shows the guide. */
  firstAccount: boolean;
  uploading: boolean;
  error: string | null;
  results: DriveUploadRow[] | null;
  onFiles: (files: File[]) => void;
  onGoogleConnect: () => void;
};

function UploadResult({ row }: { row: DriveUploadRow }) {
  const t = useTranslate();
  const tone =
    row.status === "ACCEPTED"
      ? "positive"
      : row.status === "DUPLICATE"
        ? "warning"
        : "negative";
  const Icon =
    row.status === "ACCEPTED"
      ? CheckCircle2
      : row.status === "DUPLICATE"
        ? CopyCheck
        : XCircle;
  const label =
    row.status === "ACCEPTED"
      ? t("drive.upload.accepted")
      : row.status === "DUPLICATE"
        ? t("drive.upload.duplicate")
        : t("drive.upload.invalid");
  return (
    <li className="flex flex-col gap-1 px-4 py-2 sm:flex-row sm:items-start sm:gap-3">
      <Badge tone={tone}>
        <Icon aria-hidden="true" />
        {label}
      </Badge>
      <div className="min-w-0 break-words">
        <span className="font-medium text-[var(--scry-ink2)]">
          {row.fileName}
        </span>
        {row.email ? (
          <span className={cn("block text-[12.5px]", MUTED_TEXT_CLASS)}>
            {row.email}
          </span>
        ) : null}
        {row.reason ? (
          <span className="block text-[12.5px] text-[var(--scry-danger-text)]">
            {driveReasonText(row.reason, t)}
          </span>
        ) : null}
      </div>
    </li>
  );
}

/** Where an account is connected: the guide, the key files and their results. */
export function DriveConnectPanel({
  firstAccount,
  uploading,
  error,
  results,
  onFiles,
  onGoogleConnect,
}: DriveConnectPanelProps) {
  const t = useTranslate();
  const inputRef = React.useRef<HTMLInputElement>(null);
  const [dragging, setDragging] = React.useState(false);

  const take = (list: FileList | null) => {
    const files = Array.from(list ?? []);
    if (files.length > 0 && !uploading) onFiles(files);
  };

  return (
    <section
      className={PANEL_CLASS}
      aria-labelledby="settings-drive-connect-title"
    >
      <div className={PANEL_HEADER_CLASS}>
        <h2 id="settings-drive-connect-title" className={PANEL_TITLE_CLASS}>
          {firstAccount ? t("drive.guide.title") : t("drive.connect.title")}
        </h2>
        <p className={PANEL_HELP_CLASS}>{t("drive.connect.help")}</p>
        <Button
          id="settings-drive-google-connect"
          className="mt-3"
          type="button"
          onClick={onGoogleConnect}
        >
          {t("drive.oauth.connect")}
        </Button>
      </div>

      {firstAccount ? (
        <ol
          id="settings-drive-guide"
          className="grid gap-3 p-4 pb-0 md:grid-cols-3"
        >
          {GUIDE_STEPS.map((step) => (
            <li
              key={step}
              className="rounded-[10px] border border-[var(--scry-border3)] bg-[var(--scry-inset)] p-3"
            >
              <span
                aria-hidden="true"
                className="mb-2 flex h-6 w-6 items-center justify-center rounded-full border border-[var(--scry-baccent)] bg-[rgba(var(--scry-accent-rgb),0.16)] text-xs font-semibold text-[var(--scry-accent-text)]"
              >
                {step}
              </span>
              <h3 className="font-medium text-[var(--scry-ink2)]">
                {t(`drive.guide.step${step}Title`)}
              </h3>
              <p className={cn("mt-1 text-[12.5px]", MUTED_TEXT_CLASS)}>
                {t(`drive.guide.step${step}Body`)}
              </p>
              {step === 1 ? (
                <a
                  className="mt-2 inline-block rounded-sm text-[12.5px] text-[var(--scry-accent-text)] underline underline-offset-2 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
                  href="https://console.cloud.google.com/iam-admin/serviceaccounts"
                  target="_blank"
                  rel="noreferrer"
                >
                  {t("drive.guide.openConsole")}
                </a>
              ) : null}
            </li>
          ))}
        </ol>
      ) : null}

      <div className="p-4">
        <div
          id="settings-drive-dropzone"
          onDragOver={(event) => {
            event.preventDefault();
            setDragging(true);
          }}
          onDragLeave={(event) => {
            if (!event.currentTarget.contains(event.relatedTarget as Node)) {
              setDragging(false);
            }
          }}
          onDrop={(event) => {
            event.preventDefault();
            setDragging(false);
            take(event.dataTransfer.files);
          }}
          className={cn(
            "flex flex-col items-center gap-2 rounded-[10px] border border-dashed px-4 py-6 text-center transition-colors",
            dragging
              ? "border-[var(--scry-baccent)] bg-[rgba(var(--scry-accent-rgb),0.12)]"
              : "border-[var(--scry-border)]",
          )}
        >
          <Button
            id="settings-drive-choose-files"
            type="button"
            disabled={uploading}
            onClick={() => inputRef.current?.click()}
          >
            <Upload aria-hidden="true" className="h-4 w-4" />
            {uploading ? t("drive.upload.sending") : t("drive.upload.choose")}
          </Button>
          <p className={cn("text-[12.5px]", MUTED_TEXT_CLASS)}>
            {t("drive.upload.drop")}
          </p>
          <input
            ref={inputRef}
            id="settings-drive-file-input"
            type="file"
            accept=".json,application/json"
            multiple
            className="hidden"
            onChange={(event) => {
              take(event.target.files);
              // Choosing the same file again still fires.
              event.target.value = "";
            }}
          />
        </div>
        {error ? (
          <p
            id="settings-drive-upload-error"
            role="alert"
            className="mt-3 text-[var(--scry-danger-text)]"
          >
            {error}
          </p>
        ) : null}
      </div>

      <div aria-live="polite">
        {results ? (
          <ul
            id="settings-drive-upload-results"
            aria-label={t("drive.upload.results")}
            className="divide-y divide-[var(--scry-border3)] border-t border-[var(--scry-border3)]"
          >
            {results.map((row, index) => (
              <UploadResult key={`${index}-${row.fileName}`} row={row} />
            ))}
          </ul>
        ) : null}
      </div>
    </section>
  );
}
