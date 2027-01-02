import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { useClient, useQuery } from "urql";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input, integerInputProps } from "@/components/ui/input";
import { useTranslate } from "@/lib/context/translate-context";
import {
  acquisitionSourceIndexerSettingsQuery,
  linkedSourceRefsQuery,
  linkableSourceIndexersQuery,
  type AcquisitionSourceRow,
  type DownloadClientOption,
} from "@/lib/graphql/acquisition-sources";
import { boundedQuery } from "@/lib/graphql/bounded-query";
import {
  acquisitionSourceErrorMessage,
  acquisitionSourceReasonKey,
} from "@/lib/utils/acquisition-source-error-message";
import { documentHidden } from "@/lib/utils/catalog-page-refresher";
import {
  buildSourceCreate,
  buildSourcePatch,
  type SourceDraft,
} from "@/lib/utils/acquisition-sources";

export const SELECT_CLASS =
  "h-9 w-full min-w-0 rounded-md border border-input bg-background px-2 text-sm focus-visible:outline-ring";

export type DialogProps = {
  busy: boolean;
  error: string | null;
  onClose: () => void;
  onCloseAutoFocus: (event: Event) => void;
};

export function SourceDialog({
  busy,
  children,
  error,
  onClose,
  onCloseAutoFocus,
  title,
  submitLabel,
  disabled,
  onSubmit,
}: DialogProps & {
  children: ReactNode;
  title: string;
  submitLabel: string;
  disabled?: boolean;
  onSubmit: () => void;
}) {
  const t = useTranslate();
  const trigger = useRef<HTMLElement | null>(null);
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
    >
      <DialogContent
        className="max-h-[calc(100dvh-2rem)] min-w-0 overflow-y-auto p-4 sm:p-6"
        aria-describedby={undefined}
        showCloseButton={!busy}
        onOpenAutoFocus={() => {
          trigger.current =
            document.activeElement instanceof HTMLElement
              ? document.activeElement
              : null;
        }}
        onCloseAutoFocus={(event) => {
          onCloseAutoFocus(event);
          if (!event.defaultPrevented && trigger.current?.isConnected) {
            event.preventDefault();
            trigger.current.focus();
          }
        }}
      >
        <form
          autoComplete="off"
          className="grid min-w-0 gap-4"
          onSubmit={(event) => {
            event.preventDefault();
            if (!busy && !disabled) onSubmit();
          }}
        >
          <DialogHeader className="pe-6">
            <DialogTitle>{title}</DialogTitle>
          </DialogHeader>
          {children}
          {error && (
            <p role="alert" className="text-sm text-destructive wrap-anywhere">
              {error}
            </p>
          )}
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              onClick={onClose}
              disabled={busy}
            >
              {t("label.cancel")}
            </Button>
            <Button type="submit" disabled={busy || disabled}>
              {submitLabel}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

function initialDraft(source: AcquisitionSourceRow | null): SourceDraft {
  return {
    kind: source?.kind ?? "TORZNAB",
    name: source?.name ?? "",
    baseUrl: "",
    apiKey: "",
    downloadClientId: "",
    requestLimit: source?.requestLimit?.toString() ?? "",
    windowSeconds: source?.windowSeconds?.toString() ?? "",
    maxInFlight: source?.maxInFlight?.toString() ?? "",
  };
}

type NativeSettings = {
  id: string;
  hasApiKey: boolean;
  isEnabled: boolean;
  isManaged: boolean;
};

export function AcquisitionSourceEditor({
  busy,
  error,
  onClose,
  onCloseAutoFocus,
  source,
  visible,
  clients,
  clientsLoading,
  clientsError,
  onSave,
  onRetryClients,
}: DialogProps & {
  source: AcquisitionSourceRow | null;
  visible: boolean;
  clients: readonly DownloadClientOption[];
  clientsLoading: boolean;
  clientsError: string | null;
  onSave: (input: object) => void;
  onRetryClients: () => void;
}) {
  const t = useTranslate();
  const [draft, setDraft] = useState(() => initialDraft(source));
  const [validationKey, setValidationKey] = useState<string | null>(null);
  const hintId = useId();
  const [settings, reloadSettings] = useQuery<{ indexers: NativeSettings[] }>({
    query: acquisitionSourceIndexerSettingsQuery,
    variables: { providerType: draft.kind.toLowerCase() },
    pause: !visible || !source || !!source.reason,
    requestPolicy: "network-only",
  });
  const native = settings.data?.indexers.find(
    ({ id }) => id === source?.nativeRef,
  );
  const canEditNative =
    !source ||
    (!!native && !native.isEnabled && !native.isManaged && !settings.error);
  const showServerChangeWarning =
    !!source && canEditNative && !!draft.baseUrl.trim();

  const problemKey =
    source?.reason && acquisitionSourceReasonKey(source.reason);

  function set<K extends keyof SourceDraft>(key: K, value: SourceDraft[K]) {
    setDraft((current) => ({ ...current, [key]: value }));
    setValidationKey(null);
  }

  function submit() {
    const initial = initialDraft(source);
    const result = source
      ? buildSourcePatch(
          initial,
          canEditNative
            ? draft
            : {
                ...draft,
                name: initial.name,
                baseUrl: "",
                apiKey: "",
                clearApiKey: false,
              },
        )
      : buildSourceCreate(draft);

    if ("errorKey" in result) {
      setValidationKey(result.errorKey);
    } else {
      onSave(result.input);
    }
  }

  return (
    <SourceDialog
      title={t(source ? "label.edit" : "acquisitionSources.create")}
      submitLabel={t("label.save")}
      busy={busy}
      disabled={!visible}
      error={validationKey ? t(validationKey) : error}
      onClose={onClose}
      onCloseAutoFocus={onCloseAutoFocus}
      onSubmit={submit}
    >
      {!source && (
        <label className="grid gap-1 text-sm">
          {t("label.type")}
          <select
            className={SELECT_CLASS}
            value={draft.kind}
            onChange={(event) =>
              set(
                "kind",
                event.target.value === "NEWZNAB" ? "NEWZNAB" : "TORZNAB",
              )
            }
            disabled={busy}
          >
            <option value="TORZNAB">Torznab</option>
            <option value="NEWZNAB">Newznab</option>
          </select>
        </label>
      )}
      {source && !source.reason && settings.fetching && !native && (
        <p role="status" className="text-sm text-muted-foreground">
          {t("label.loading")}
        </p>
      )}
      {settings.error && (
        <div className="space-y-1 text-sm" role="alert">
          <p>
            {acquisitionSourceErrorMessage(
              settings.error,
              t("acquisitionSources.loadError"),
              t,
            )}
          </p>
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={!visible || busy}
            onClick={() => reloadSettings({ requestPolicy: "network-only" })}
          >
            {t("label.retry")}
          </Button>
        </div>
      )}
      {native && !canEditNative && !settings.error && (
        <p className="text-sm text-muted-foreground">
          {t("error.reason.ACQUISITION_SOURCE_INDEXER_EDIT_BLOCKED")}
        </p>
      )}
      {(!source || native) && (
        <label className="grid gap-1 text-sm">
          {t("label.name")}
          <Input
            value={draft.name}
            onChange={(event) => set("name", event.target.value)}
            required
            disabled={busy || !canEditNative}
          />
        </label>
      )}
      {(!source || native) && (
        <div className="grid gap-2">
          <label className="grid gap-1 text-sm">
            {t("settings.baseUrl")}
            <Input
              type="password"
              inputMode="url"
              autoComplete="new-password"
              ignorePasswordManagers
              aria-describedby={showServerChangeWarning ? hintId : undefined}
              value={draft.baseUrl}
              onChange={(event) => set("baseUrl", event.target.value)}
              required={!source}
              disabled={busy || !canEditNative}
            />
            {native && (
              <span className="text-xs text-muted-foreground">
                {t("acquisitionSources.baseUrlStored")}
              </span>
            )}
          </label>
          <label className="grid gap-1 text-sm">
            {t("settings.apiKey")}
            <Input
              type="password"
              autoComplete="new-password"
              ignorePasswordManagers
              value={draft.apiKey}
              onChange={(event) => set("apiKey", event.target.value)}
              disabled={busy || !canEditNative || draft.clearApiKey}
            />
            {native && (
              <span className="text-xs text-muted-foreground">
                {t(
                  native.hasApiKey
                    ? "settings.apiKeyConfigured"
                    : "settings.apiKeyMissing",
                )}
              </span>
            )}
          </label>
          {native?.hasApiKey && canEditNative && (
            <label className="flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                checked={!!draft.clearApiKey}
                onChange={(event) => set("clearApiKey", event.target.checked)}
                disabled={busy}
              />
              {t("settings.clearSavedApiKey")}
            </label>
          )}
          <p
            id={hintId}
            role="status"
            className="text-xs text-muted-foreground"
          >
            {showServerChangeWarning && t("acquisitionSources.serverChange")}
          </p>
        </div>
      )}
      {source?.reason && (
        <p className="text-sm text-muted-foreground">
          {problemKey ? t(problemKey) : source.reason}
        </p>
      )}
      {!source && (
        <div className="space-y-2">
          <label className="grid gap-1 text-sm">
            {t("settings.indexerDownloadClient")}
            <select
              className={SELECT_CLASS}
              value={draft.downloadClientId}
              disabled={busy || clientsLoading || !!clientsError}
              onChange={(event) => set("downloadClientId", event.target.value)}
            >
              <option value="">
                {t(clientsLoading ? "label.loading" : "label.none")}
              </option>
              {clients.map((client) => (
                <option key={client.id} value={client.id}>
                  {client.name}
                </option>
              ))}
            </select>
          </label>
          {clientsError && (
            <div className="space-y-1 text-sm" role="alert">
              <p>{clientsError}</p>
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={!visible || busy || clientsLoading}
                onClick={onRetryClients}
              >
                {t("label.retry")}
              </Button>
            </div>
          )}
        </div>
      )}
      <fieldset className="grid min-w-0 gap-2 sm:grid-cols-3" disabled={busy}>
        <legend className="mb-2 text-sm font-medium">
          {t("acquisitionSources.limits")}
        </legend>
        <label className="grid min-w-0 gap-1 text-sm">
          {t("acquisitionSources.requestLimit")}
          <Input
            {...integerInputProps}
            value={draft.requestLimit}
            onChange={(event) => set("requestLimit", event.target.value)}
          />
        </label>
        <label className="grid min-w-0 gap-1 text-sm">
          {t("acquisitionSources.window")}
          <Input
            {...integerInputProps}
            value={draft.windowSeconds}
            onChange={(event) => set("windowSeconds", event.target.value)}
          />
        </label>
        <label className="grid min-w-0 gap-1 text-sm">
          {t("acquisitionSources.maxInFlight")}
          <Input
            {...integerInputProps}
            value={draft.maxInFlight}
            onChange={(event) => set("maxInFlight", event.target.value)}
          />
        </label>
      </fieldset>
    </SourceDialog>
  );
}

type LinkCatalog = {
  torznab: DownloadClientOption[];
  newznab: DownloadClientOption[];
};
type LinkOption = DownloadClientOption & { provider: "Torznab" | "Newznab" };
type LinkScan = { options: LinkOption[] } | { error: unknown };

export function LinkAcquisitionSourceDialog({
  busy,
  error,
  visible,
  onClose,
  onCloseAutoFocus,
  onLink,
}: DialogProps & {
  visible: boolean;
  onLink: (id: string) => void;
}) {
  const t = useTranslate();
  const client = useClient();
  const [result, setResult] = useState<LinkScan | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [selected, setSelected] = useState("");
  const options = result && "options" in result ? result.options : null;
  const readError =
    result && "error" in result
      ? acquisitionSourceErrorMessage(
          result.error,
          t("acquisitionSources.loadError"),
          t,
        )
      : null;

  useEffect(() => {
    if (!visible || documentHidden()) return;
    const controller = new AbortController();
    const { signal } = controller;
    const context = { requestPolicy: "network-only" as const };

    async function loadOptions() {
      const catalog = await boundedQuery(
        client.query<LinkCatalog>(linkableSourceIndexersQuery, {}, context),
        signal,
      );
      if (signal.aborted || documentHidden()) return;
      if (catalog.error || !catalog.data) throw catalog.error;

      const candidates = new Map<string, LinkOption>();
      for (const indexer of catalog.data.torznab)
        candidates.set(indexer.id, { ...indexer, provider: "Torznab" });
      for (const indexer of catalog.data.newznab)
        candidates.set(indexer.id, { ...indexer, provider: "Newznab" });

      const first = 100;
      for (let offset = 0; candidates.size > 0; offset += first) {
        const response = await boundedQuery(
          client.query<{
            acquisitionSources: {
              nodes: { nativeRef: string }[];
              hasMore: boolean;
            };
          }>(linkedSourceRefsQuery, { first, offset }, context),
          signal,
        );
        if (signal.aborted || documentHidden()) return;
        if (response.error || !response.data) throw response.error;

        const { nodes, hasMore } = response.data.acquisitionSources;
        for (const { nativeRef } of nodes) candidates.delete(nativeRef);
        if (!hasMore) break;
      }
      setResult({ options: [...candidates.values()] });
    }
    void loadOptions().catch((error: unknown) => {
      if (!signal.aborted && !documentHidden()) setResult({ error });
    });
    return () => controller.abort();
  }, [attempt, client, visible]);

  return (
    <SourceDialog
      title={t("acquisitionSources.link")}
      submitLabel={t("acquisitionSources.link")}
      busy={busy}
      disabled={!visible || !options?.some(({ id }) => id === selected)}
      error={error ?? readError}
      onClose={onClose}
      onCloseAutoFocus={onCloseAutoFocus}
      onSubmit={() => onLink(selected)}
    >
      {!result && (
        <p role="status" className="text-sm text-muted-foreground">
          {t("label.loading")}
        </p>
      )}
      {readError && (
        <Button
          type="button"
          variant="outline"
          className="justify-self-start"
          disabled={!visible || busy}
          onClick={() => {
            setResult(null);
            setAttempt((value) => value + 1);
          }}
        >
          {t("label.retry")}
        </Button>
      )}
      {options?.length === 0 && (
        <p className="text-sm text-muted-foreground">
          {t("acquisitionSources.noLinkable")}
        </p>
      )}
      {!!options?.length && (
        <label className="grid gap-1 text-sm">
          {t("settings.pluginCategoryIndexer")}
          <select
            className={SELECT_CLASS}
            value={selected}
            disabled={busy}
            onChange={(event) => setSelected(event.target.value)}
            required
          >
            <option value="">{t("label.none")}</option>
            {options.map((indexer) => (
              <option key={indexer.id} value={indexer.id}>
                {indexer.name} · {indexer.provider}
              </option>
            ))}
          </select>
        </label>
      )}
    </SourceDialog>
  );
}
