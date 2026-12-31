import * as React from "react";
import { FileUp } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { getAuthlessWebClientProof } from "@/lib/authless-web-client";
import { useTranslate } from "@/lib/context/translate-context";
import { getAuthToken } from "@/lib/hooks/use-auth";
import { getRuntimeBackendUrl } from "@/lib/runtime-config";
import {
  analyzeCatalogFile,
  catalogFileError,
} from "@/lib/utils/catalog-file-upload";
import type { CatalogFileAnalysis } from "@/lib/utils/catalog-source-accounts";
import { catalogSourceReasonKey } from "@/lib/utils/catalog-source-error-message";

type Props = {
  accountId?: string;
  replacingFile?: boolean;
  focusInput?: React.RefObject<HTMLInputElement | null>;
  analysis?: CatalogFileAnalysis;
  onAnalysis: (analysis?: CatalogFileAnalysis) => void;
};

export function CatalogFilePicker({
  analysis,
  onAnalysis,
  accountId,
  replacingFile,
  focusInput,
}: Props) {
  const t = useTranslate();
  const input = React.useRef<HTMLInputElement>(null);
  const active = React.useRef<AbortController | null>(null);
  const [percent, setPercent] = React.useState<number | null>(null);
  const [errorKey, setErrorKey] = React.useState<string | null>(null);
  const busy = percent !== null;
  const status =
    percent === 100
      ? t("catalogSources.accounts.analyzingFile")
      : t("catalogSources.accounts.fileProgress");

  // Switching kinds, closing the card and dismissing the dialog all unmount this picker.
  React.useLayoutEffect(() => () => active.current?.abort(), []);

  async function choose(file: File) {
    if (active.current || input.current?.matches(":disabled")) return;
    onAnalysis(undefined);
    const invalid = catalogFileError(file);
    setErrorKey(invalid);
    if (invalid) return;
    const controller = new AbortController();
    active.current = controller;
    const { signal } = controller;
    setPercent(0);
    try {
      const token = getAuthToken();
      const proof = token ? null : await getAuthlessWebClientProof();
      if (signal.aborted) return;
      const url = getRuntimeBackendUrl("/api/catalog-sources/analyze-m3u");
      const send = (store: boolean) =>
        analyzeCatalogFile({
          file,
          token,
          proof,
          signal,
          request: new XMLHttpRequest(),
          url: store
            ? url +
              "?store=true" +
              (accountId ? "&accountId=" + encodeURIComponent(accountId) : "")
            : url,
          onProgress: setPercent,
        });
      let result = await send(Boolean(replacingFile));
      if (signal.aborted) return;
      if (
        !replacingFile &&
        result &&
        "analysis" in result &&
        result.analysis.reason === "CATALOG_SOURCE_FILE_NOT_CONVERTIBLE"
      ) {
        setPercent(0);
        result = await send(true);
      }
      if (!result || signal.aborted) return;
      if ("analysis" in result) onAnalysis(result.analysis);
      else setErrorKey(result.errorKey);
    } catch {
      if (!signal.aborted) setErrorKey("catalogSources.uploadError");
    } finally {
      if (!signal.aborted) {
        setPercent(null);
        active.current = null;
      }
    }
  }

  return (
    <div className="min-w-0 space-y-2 text-sm">
      <label
        className="relative flex min-h-24 flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-input bg-muted/30 p-3 text-center break-words hover:bg-muted focus-within:ring-2 focus-within:ring-ring"
        onDragOver={(event) => event.preventDefault()}
        onDrop={(event) => {
          event.preventDefault();
          const file = event.dataTransfer.files[0];
          if (file) void choose(file);
        }}
      >
        <FileUp aria-hidden="true" className="size-5 text-muted-foreground" />
        {t("catalogSources.accounts.chooseFile")}
        <input
          ref={(element) => {
            input.current = element;
            if (focusInput) focusInput.current = element;
          }}
          type="file"
          accept=".m3u,.m3u8,.gz"
          className="absolute inset-0 size-full cursor-pointer opacity-0"
          aria-disabled={busy}
          onClick={(event) => {
            if (busy) event.preventDefault();
          }}
          onChange={(event) => {
            const file = event.target.files?.[0];
            event.target.value = "";
            if (file) void choose(file);
          }}
        />
      </label>
      <div role="status" aria-atomic="true" className="space-y-2 break-words">
        {busy ? (
          <p>{status}</p>
        ) : analysis ? (
          <>
            <p className="text-muted-foreground tabular-nums">
              {t("catalogSources.accounts.fileSummary", {
                movies: analysis.movies,
                episodes: analysis.episodes,
                live: analysis.live,
                rejected: analysis.rejected,
                servers: analysis.serversCapped
                  ? `${analysis.servers}+`
                  : analysis.servers,
              })}
            </p>
            <p
              className={
                analysis.analysisId
                  ? "font-medium"
                  : "text-[var(--scry-danger-text)]"
              }
            >
              {analysis.convertible
                ? t("catalogSources.accounts.fileConvertible")
                : analysis.analysisId
                  ? [
                      replacingFile
                        ? null
                        : t("catalogSources.refusal.fileNotConvertible"),
                      t("catalogSources.accounts.fileStored"),
                    ]
                      .filter(Boolean)
                      .join(" ")
                  : t(
                      catalogSourceReasonKey(analysis.reason) ??
                        "catalogSources.refusal.fileNotConvertible",
                    )}
            </p>
            {analysis.added != null && analysis.removed != null && (
              <p className="font-medium tabular-nums">
                {t("catalogSources.accounts.fileDelta", {
                  added: analysis.added,
                  removed: analysis.removed,
                })}
              </p>
            )}
          </>
        ) : errorKey ? (
          <p className="text-[var(--scry-danger-text)]">{t(errorKey)}</p>
        ) : (
          <p className="text-muted-foreground">
            {t("catalogSources.accounts.fileRequired")}
          </p>
        )}
      </div>
      {busy ? (
        <>
          <Progress value={percent} max={100} aria-label={status} />
          <Button
            type="button"
            variant="outline"
            className="min-h-11"
            aria-label={`${t("label.cancel")} · ${t("catalogSources.accounts.file")}`}
            onClick={() => {
              active.current?.abort();
              active.current = null;
              setPercent(null);
              input.current?.focus();
            }}
          >
            {t("label.cancel")}
          </Button>
        </>
      ) : null}
    </div>
  );
}
