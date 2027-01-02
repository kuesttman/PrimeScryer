import { useId, useRef, useState } from "react";
import { KeyRound, Pencil, Trash2 } from "lucide-react";

import { DecisionTag } from "@/components/common/decision-tag";
import { IconBadge } from "@/components/common/icon-badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import type {
  IndexSource,
  IndexSourceInput,
} from "@/lib/graphql/index-sources";
import { formatUiDateTime } from "@/lib/utils/date-format";
import {
  indexSourceInput,
  indexSourceResultTag,
} from "@/lib/utils/index-sources";

function LastRead({ source }: { source: IndexSource }) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  if (!source.resultCode || !source.checkedAt)
    return (
      <span className="text-muted-foreground">
        {t("acquisitionSources.untested")}
      </span>
    );
  const tag = indexSourceResultTag(source.resultCode);
  return (
    <>
      <DecisionTag
        label={tag ? t(tag.key) : source.resultCode}
        tone={tag?.tone ?? "outline"}
        symbol={tag?.symbol ?? "question"}
      />
      <p className="text-xs text-muted-foreground">
        {t("acquisitionSources.lastTest")}:{" "}
        <time dateTime={source.checkedAt}>
          {formatUiDateTime(source.checkedAt, dateTimeFormat, {
            fallback: source.checkedAt,
          })}
        </time>
      </p>
      {source.itemCount !== null ? (
        <p className="text-xs text-muted-foreground tabular-nums">
          {t("indexSources.items", { count: source.itemCount })}
        </p>
      ) : null}
    </>
  );
}

export function IndexSourceList({
  sources,
  canEdit,
  busy,
  testing,
  onTest,
  onEdit,
  onRemove,
}: {
  sources: readonly IndexSource[];
  canEdit: boolean;
  busy: boolean;
  testing: ReadonlySet<string>;
  onTest: (source: IndexSource) => void;
  onEdit: (source: IndexSource) => void;
  onRemove: (source: IndexSource) => void;
}) {
  const t = useTranslate();
  return (
    <ul
      role="list"
      className="divide-y divide-[var(--scry-border3)] text-sm"
      aria-busy={busy || undefined}
    >
      {sources.map((source) => {
        const reading = testing.has(source.id);
        const testLabel = t(reading ? "setup.testing" : "label.testConnection");
        return (
          <li
            key={source.id}
            className="grid min-w-0 gap-3 px-4 py-3 md:grid-cols-[minmax(0,2fr)_minmax(0,1fr)_auto] md:items-center"
          >
            <div className="min-w-0 space-y-1.5 wrap-anywhere">
              <h3 className="font-medium">{source.name}</h3>
              <p className="text-xs text-muted-foreground">
                <bdi>{source.baseUrl}</bdi>
              </p>
              {source.hasPassword ? (
                <IconBadge
                  icon={KeyRound}
                  label={t("indexSources.hasPassword")}
                  tone="outline"
                />
              ) : null}
            </div>
            <div className="min-w-0 space-y-1" aria-live="polite">
              <LastRead source={source} />
            </div>
            {canEdit ? (
              <div
                role="group"
                aria-label={`${source.name} · ${t("label.actions")}`}
                className="flex flex-wrap items-center gap-1"
              >
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  aria-label={`${testLabel} · ${source.name}`}
                  aria-busy={reading || undefined}
                  aria-disabled={busy || reading}
                  className="aria-disabled:opacity-50"
                  onClick={() => {
                    if (!busy && !reading) onTest(source);
                  }}
                >
                  {testLabel}
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  aria-label={`${t("label.edit")} · ${source.name}`}
                  title={t("label.edit")}
                  disabled={busy || reading}
                  onClick={() => onEdit(source)}
                >
                  <Pencil aria-hidden />
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  aria-label={`${t("label.remove")} · ${source.name}`}
                  title={t("label.remove")}
                  disabled={busy || reading}
                  onClick={() => onRemove(source)}
                >
                  <Trash2 aria-hidden />
                </Button>
              </div>
            ) : null}
          </li>
        );
      })}
    </ul>
  );
}

export function IndexSourceForm({
  source,
  busy,
  error,
  onCancel,
  onSave,
}: {
  source: IndexSource | null;
  busy: boolean;
  error: string | null;
  onCancel: () => void;
  onSave: (input: IndexSourceInput) => void;
}) {
  const t = useTranslate();
  const id = useId();
  const [draft, setDraft] = useState({
    name: source?.name ?? "",
    baseUrl: source?.baseUrl ?? "",
    password: "",
    removePassword: false,
  });
  return (
    <form
      autoComplete="off"
      className="grid min-w-0 gap-4"
      onSubmit={(event) => {
        event.preventDefault();
        if (!busy) onSave(indexSourceInput(draft));
      }}
    >
      <div className="space-y-1.5">
        <Label htmlFor={`${id}-name`}>{t("label.name")}</Label>
        <Input
          id={`${id}-name`}
          required
          maxLength={120}
          value={draft.name}
          onChange={(event) => setDraft({ ...draft, name: event.target.value })}
        />
      </div>
      <div className="space-y-1.5">
        <Label htmlFor={`${id}-address`}>{t("indexSources.address")}</Label>
        <Input
          id={`${id}-address`}
          type="url"
          required
          maxLength={2048}
          value={draft.baseUrl}
          aria-describedby={`${id}-address-help`}
          onChange={(event) =>
            setDraft({ ...draft, baseUrl: event.target.value })
          }
        />
        <p
          id={`${id}-address-help`}
          className="text-xs text-muted-foreground wrap-anywhere"
        >
          {t("indexSources.addressHelp", {
            example: "https://site.example/0:/",
          })}
        </p>
        {/^\s*http:/i.test(draft.baseUrl) ? (
          <p role="status" className="text-xs text-[var(--scry-warning-text)]">
            {t("indexSources.http")}
          </p>
        ) : null}
      </div>
      <div className="space-y-1.5">
        <Label htmlFor={`${id}-password`}>{t("indexSources.password")}</Label>
        <Input
          id={`${id}-password`}
          type="password"
          ignorePasswordManagers
          maxLength={1024}
          disabled={draft.removePassword}
          value={draft.password}
          aria-describedby={`${id}-password-help`}
          onChange={(event) =>
            setDraft({ ...draft, password: event.target.value })
          }
        />
        <p id={`${id}-password-help`} className="text-xs text-muted-foreground">
          {t(
            source?.hasPassword
              ? "indexSources.passwordKeep"
              : "indexSources.passwordHelp",
          )}
        </p>
        {source?.hasPassword ? (
          <div className="flex items-center gap-2 pt-1">
            <Checkbox
              id={`${id}-remove`}
              checked={draft.removePassword}
              onCheckedChange={(checked) =>
                setDraft({
                  ...draft,
                  password: "",
                  removePassword: checked === true,
                })
              }
            />
            <Label htmlFor={`${id}-remove`}>
              {t("indexSources.removePassword")}
            </Label>
          </div>
        ) : null}
      </div>
      {error ? (
        <p role="alert" className="text-sm text-destructive wrap-anywhere">
          {error}
        </p>
      ) : null}
      <DialogFooter>
        <Button
          type="button"
          variant="outline"
          onClick={onCancel}
          disabled={busy}
        >
          {t("label.cancel")}
        </Button>
        <Button type="submit" disabled={busy}>
          {t("label.save")}
        </Button>
      </DialogFooter>
    </form>
  );
}

export function IndexSourceDialog(
  props: Parameters<typeof IndexSourceForm>[0],
) {
  const t = useTranslate();
  const { source, busy, onCancel } = props;
  const trigger = useRef<HTMLElement | null>(null);
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onCancel();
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
          if (!trigger.current?.isConnected) return;
          event.preventDefault();
          trigger.current.focus();
        }}
      >
        <DialogHeader className="pe-6">
          <DialogTitle>
            {t(source ? "indexSources.edit" : "indexSources.add")}
          </DialogTitle>
        </DialogHeader>
        <IndexSourceForm {...props} />
      </DialogContent>
    </Dialog>
  );
}
