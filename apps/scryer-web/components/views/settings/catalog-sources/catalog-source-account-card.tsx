import * as React from "react";
import {
  Check,
  Clock,
  Eye,
  EyeOff,
  Link2Off,
  Lock,
  Pause,
  Plug,
  Timer,
  TriangleAlert,
} from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import {
  MAX_ACCOUNT_CONNECTIONS,
  type CatalogAccountDraft,
  EMPTY_ACCOUNT_ADDRESS,
  accountDraftExpiration,
  accountFilePending,
  accountKindPatch,
  accountStatus,
  effectiveConnections,
  expirationWithDate,
  expirationWithTime,
} from "@/lib/utils/catalog-source-accounts";
import { catalogSourceReasonText } from "@/lib/utils/catalog-source-error-message";
import { formatBytes } from "@/lib/utils/activity-utils";
import { formatUiDateTime } from "@/lib/utils/date-format";

import { CatalogFilePicker } from "./catalog-file-picker";

const FIELD_CLASS = "min-h-11 min-w-0";
const BUTTON_CLASS = "min-h-11 whitespace-normal";
const SECRET_INPUT_PROPS = {
  "data-1p-ignore": "true",
  "data-lpignore": "true",
  "data-bwignore": "true",
  "data-form-type": "other",
  "data-protonpass-ignore": "true",
  spellCheck: false,
} as const;

const stateBadge = {
  active: { Icon: Check, tone: "positive", key: "catalogSources.active" },
  expiring: {
    Icon: Clock,
    tone: "warning",
    key: "catalogSources.accounts.expiring",
  },
  expired: {
    Icon: TriangleAlert,
    tone: "negative",
    key: "catalogSources.accounts.expired",
  },
  blocked: {
    Icon: Lock,
    tone: "negative",
    key: "catalogSources.accounts.blocked",
  },
  disabled: {
    Icon: Pause,
    tone: "neutral",
    key: "catalogSources.accounts.disabled",
  },
  missing: {
    Icon: Link2Off,
    tone: "neutral",
    key: "catalogSources.urlMissing",
  },
} as const;

export function accountNameFieldId(key: string): string {
  return `catalog-account-${key}-name`;
}

type Props = {
  row: CatalogAccountDraft;
  now: number;
  onChange: (changes: Partial<CatalogAccountDraft>) => void;
  checking: boolean;
  onCheck: (accountId: string) => void;
  onRemove: () => void;
};

export function CatalogSourceAccountCard({
  row,
  now,
  onChange,
  checking,
  onCheck,
  onRemove,
}: Props) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  const prefix = `catalog-account-${row.key}`;
  const title = row.label.trim() || row.defaultLabel;
  const stored = row.saved?.hasUrl && !row.replacing;
  const [urlShown, setUrlShown] = React.useState(false);
  // A saved account starts as one line, so a source with many stays readable.
  const [editing, setEditing] = React.useState(!row.saved);
  // A refusal opens it for good: typing the fix must not fold it again.
  if (row.errorKey && !editing) setEditing(true);
  const open = editing || Boolean(row.errorKey);
  const focusName = React.useRef(false);
  const focusEdit = React.useRef(false);
  const editRef = React.useRef<HTMLButtonElement>(null);
  const dateRef = React.useRef<HTMLInputElement>(null);
  const replaceRef = React.useRef<HTMLButtonElement>(null);
  const focusCredential = React.useRef(false);
  const focusReplace = React.useRef(false);
  const firstCredential = React.useRef<HTMLInputElement>(null);

  React.useLayoutEffect(() => {
    if (focusCredential.current) {
      focusCredential.current = false;
      firstCredential.current?.focus();
    }
    if (focusReplace.current) {
      focusReplace.current = false;
      replaceRef.current?.focus();
    }
    if (focusName.current) {
      focusName.current = false;
      document.getElementById(accountNameFieldId(row.key))?.focus();
    }
    if (focusEdit.current) {
      focusEdit.current = false;
      editRef.current?.focus();
    }
  }, [row.kind, row.key, row.removing, stored, open]);

  const patch = (changes: Partial<CatalogAccountDraft>) =>
    onChange({
      errorKey: row.uncertain ? row.errorKey : undefined,
      ...changes,
    });

  const chooseKind = (kind: CatalogAccountDraft["kind"]) => {
    if (kind === row.kind) return;
    setUrlShown(false);
    patch(accountKindPatch(row, kind));
  };

  const noteIncompleteDate = (
    event: React.SyntheticEvent<HTMLInputElement>,
  ) => {
    const incomplete = event.currentTarget.validity.badInput;
    if (incomplete !== Boolean(row.expiresIncomplete)) {
      patch({ expiresIncomplete: incomplete });
    }
  };

  const saved = row.saved;
  const provider = stored && saved?.providerStatus ? saved : null;
  const manual = accountDraftExpiration(row);
  const expiration = manual === null ? provider?.providerExpiresAt : manual;
  // An answer without a date never offers to clear the one typed here.
  const differentDate = Boolean(
    provider?.providerExpiresAt &&
    manual &&
    Date.parse(manual) !== Date.parse(provider.providerExpiresAt),
  );
  const differentLimit =
    provider?.providerConnections != null &&
    provider.providerConnections !== Number(row.connections);
  const past = Boolean(expiration && Date.parse(expiration) <= now);
  const status = row.saved
    ? accountStatus(
        {
          ...row.saved,
          providerStatus: provider?.providerStatus,
          enabled: row.enabled,
          expiresAt: expiration ?? null,
        },
        now,
      )
    : null;
  const badge = status ? stateBadge[status.state] : null;
  const cooldownReason = row.saved?.transferStatus?.cooldownReason;
  const kindLabel = (kind: CatalogAccountDraft["kind"]) =>
    kind === "M3U_FILE"
      ? t("catalogSources.accounts.file")
      : kind === "M3U_URL"
        ? t("catalogSources.accounts.m3u")
        : "Xtream Codes";

  return (
    <section
      aria-labelledby={`${prefix}-title`}
      className="flex min-w-0 flex-col gap-3 rounded-lg border border-border bg-card p-3 sm:p-4"
    >
      <header>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h4
            id={`${prefix}-title`}
            className="min-w-0 font-medium break-words"
          >
            {title}
          </h4>
          {!row.removing && status && badge ? (
            <div className="flex min-w-0 flex-wrap gap-1">
              <Badge tone={badge.tone} className="max-w-full whitespace-normal">
                <badge.Icon aria-hidden="true" />
                {t(badge.key, { count: status.days })}
              </Badge>
              {status.activeTransfers > 0 ? (
                <Badge tone="info" className="max-w-full whitespace-normal">
                  <Plug aria-hidden="true" />
                  {t("catalogSources.accounts.inUse", {
                    used: status.activeTransfers,
                    capacity: saved && effectiveConnections(saved),
                  })}
                </Badge>
              ) : null}
              {status.waiting ? (
                <Badge tone="warning" className="max-w-full whitespace-normal">
                  <Timer aria-hidden="true" />
                  {t("catalogSources.accounts.waiting")}
                </Badge>
              ) : null}
            </div>
          ) : null}
        </div>
        {!row.removing && status?.waiting && cooldownReason ? (
          <p className="mt-2 text-xs break-words text-muted-foreground">
            {catalogSourceReasonText(cooldownReason, t)}
          </p>
        ) : null}

        <div aria-live="polite" aria-atomic="true">
          {row.errorKey ? (
            <p className="mt-2 rounded-md border border-[var(--scry-danger-border)] bg-[var(--scry-danger-bg)] p-2 text-sm break-words text-[var(--scry-danger-text)]">
              {t(row.errorKey)}
            </p>
          ) : null}
        </div>
      </header>
      {saved?.kind === "FILE" && !row.removing && (
        <p className="break-words text-sm text-muted-foreground">
          {saved.fileUploadedAt && saved.fileSize != null
            ? [
                formatBytes(saved.fileSize),
                formatUiDateTime(saved.fileUploadedAt, dateTimeFormat),
              ].join(" · ")
            : t("catalogSources.refusal.fileUploadRequired")}
        </p>
      )}
      {stored && saved && saved.kind !== "FILE" && !row.removing ? (
        <div className="space-y-2 text-sm">
          <div className="flex flex-wrap items-center gap-2">
            <Button
              type="button"
              variant="outline"
              className={BUTTON_CLASS}
              disabled={checking || row.uncertain}
              aria-busy={checking}
              onClick={() => onCheck(saved.id)}
            >
              {t(
                checking
                  ? "appUpgrade.phase.checking"
                  : "catalogSources.accounts.check",
              )}
            </Button>
            {saved.checkedAt ? (
              <span className="text-xs text-muted-foreground">
                {t("catalogSources.accounts.checkedAt", {
                  date: formatUiDateTime(saved.checkedAt, dateTimeFormat),
                })}
              </span>
            ) : null}
          </div>
          <div aria-live="polite" className="space-y-1 break-words">
            {row.checkErrorKey || saved.checkReason ? (
              <p className="text-[var(--scry-warning-text)]">
                {row.checkErrorKey
                  ? t(row.checkErrorKey)
                  : catalogSourceReasonText(saved.checkReason!, t)}
              </p>
            ) : null}
            {provider ? (
              <>
                <p className="font-medium">
                  {t("settings.provider")} ·{" "}
                  {t(
                    {
                      ACTIVE: "catalogSources.active",
                      EXPIRED: "catalogSources.accounts.expired",
                      BLOCKED: "catalogSources.accounts.blocked",
                      UNKNOWN: "label.unknown",
                    }[provider.providerStatus!],
                  )}
                </p>
                <div className="flex flex-wrap items-center gap-2">
                  {provider.providerExpiresAt
                    ? t("catalogSources.accounts.validUntil", {
                        date: formatUiDateTime(
                          provider.providerExpiresAt,
                          dateTimeFormat,
                        ),
                      })
                    : t("catalogSources.accounts.noExpiration")}
                  {differentDate ? (
                    <>
                      <Badge tone="warning">
                        {t("catalogSources.accounts.differs")}
                      </Badge>
                      <Button
                        type="button"
                        variant="outline"
                        className={BUTTON_CLASS}
                        onClick={() =>
                          patch({
                            expiresLocal: "",
                            expiresTime: undefined,
                            expiresIncomplete: false,
                          })
                        }
                      >
                        {t("catalogSources.accounts.useProvider")}
                      </Button>
                    </>
                  ) : null}
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  {t("catalogSources.accounts.connections")} ·{" "}
                  {t("catalogSources.accounts.inUse", {
                    used: provider.providerActiveConnections ?? "—",
                    capacity: provider.providerConnections ?? "—",
                  })}
                  {differentLimit && provider.providerConnections != null ? (
                    <>
                      <Badge tone="warning">
                        {t("catalogSources.accounts.differs")}
                      </Badge>
                      {provider.providerConnections <=
                      MAX_ACCOUNT_CONNECTIONS ? (
                        <Button
                          type="button"
                          variant="outline"
                          className={BUTTON_CLASS}
                          onClick={() =>
                            patch({
                              connections: String(provider.providerConnections),
                            })
                          }
                        >
                          {t("catalogSources.accounts.useProvider")}
                        </Button>
                      ) : null}
                    </>
                  ) : null}
                </div>
              </>
            ) : null}
          </div>
        </div>
      ) : null}
      {row.removing ? (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p className="text-sm text-muted-foreground">
            {t("catalogSources.accounts.removeDescription")}
          </p>
          <Button
            type="button"
            variant="outline"
            className={BUTTON_CLASS}
            onClick={() => {
              if (open) focusName.current = true;
              else focusEdit.current = true;
              patch({ removing: false });
            }}
          >
            {t("label.cancel")}
          </Button>
        </div>
      ) : !open ? (
        <div className="flex items-center justify-between gap-3">
          <p className="min-w-0 flex-1 text-sm break-words text-muted-foreground">
            {[
              kindLabel(row.fileAnalysis?.convertible ? "XTREAM" : row.kind),
              expiration
                ? t("catalogSources.accounts.validUntil", {
                    date: formatUiDateTime(expiration, dateTimeFormat),
                  })
                : null,
              `${t("catalogSources.accounts.connections")}: ${row.connections}`,
            ]
              .filter(Boolean)
              .join(" · ")}
          </p>
          <Button
            type="button"
            variant="outline"
            className={BUTTON_CLASS}
            ref={editRef}
            aria-expanded={false}
            aria-describedby={`${prefix}-title`}
            onClick={() => {
              focusName.current = true;
              setEditing(true);
            }}
          >
            {t("label.edit")}
          </Button>
        </div>
      ) : (
        <>
          <div className="space-y-1.5">
            <Label htmlFor={accountNameFieldId(row.key)}>
              {t("catalogSources.accounts.name")}
            </Label>
            <Input
              id={accountNameFieldId(row.key)}
              className={FIELD_CLASS}
              value={row.label}
              placeholder={row.defaultLabel}
              onChange={(event) => patch({ label: event.target.value })}
              maxLength={120}
              autoComplete="off"
            />
          </div>

          <div
            role="group"
            aria-label={t("catalogSources.columnOrigin")}
            className="grid grid-cols-1 gap-2 sm:grid-cols-3"
          >
            {(["M3U_URL", "XTREAM", "M3U_FILE"] as const).map((kind) => (
              <Button
                key={kind}
                type="button"
                className={`${BUTTON_CLASS} h-auto min-w-0 px-2 py-2`}
                disabled={saved?.kind === "FILE" && kind !== "M3U_FILE"}
                variant={row.kind === kind ? "default" : "outline"}
                aria-pressed={row.kind === kind}
                onClick={() => chooseKind(kind)}
              >
                {kindLabel(kind)}
              </Button>
            ))}
          </div>

          {stored ? (
            <div className="flex flex-wrap items-center justify-between gap-2">
              <p className="inline-flex items-center gap-1.5 text-sm text-muted-foreground">
                <Lock className="size-4 shrink-0" aria-hidden="true" />
                {saved?.kind === "FILE"
                  ? t("catalogSources.accounts.file")
                  : t("catalogSources.accounts.stored")}
              </p>
              <Button
                type="button"
                variant="outline"
                className={BUTTON_CLASS}
                ref={replaceRef}
                onClick={() => {
                  focusCredential.current = true;
                  patch({ replacing: true });
                }}
              >
                {t(
                  saved?.kind === "FILE"
                    ? "catalogSources.accounts.fileReplace"
                    : "catalogSources.accounts.replace",
                )}
              </Button>
            </div>
          ) : (
            <div className="space-y-3">
              {row.kind === "M3U_FILE" ? (
                <CatalogFilePicker
                  accountId={saved?.id}
                  replacingFile={saved?.kind === "FILE"}
                  focusInput={firstCredential}
                  analysis={row.fileAnalysis}
                  onAnalysis={(fileAnalysis) => patch({ fileAnalysis })}
                />
              ) : row.kind === "M3U_URL" ? (
                <div className="space-y-1.5">
                  <Label htmlFor={`${prefix}-url`}>
                    {t("catalogSources.accounts.m3u")}
                  </Label>
                  <div className="relative">
                    <Input
                      {...SECRET_INPUT_PROPS}
                      id={`${prefix}-url`}
                      ref={firstCredential}
                      className={`${FIELD_CLASS} pr-12`}
                      type={urlShown ? "text" : "password"}
                      autoComplete="new-password"
                      placeholder="https://"
                      value={row.url}
                      onChange={(event) => patch({ url: event.target.value })}
                    />
                    <Button
                      type="button"
                      variant="ghost"
                      size="icon"
                      className="absolute inset-y-0 right-0 size-11"
                      aria-label={t(
                        urlShown
                          ? "catalogSources.hideUrl"
                          : "catalogSources.showUrl",
                      )}
                      aria-pressed={urlShown}
                      aria-controls={`${prefix}-url`}
                      onClick={() => setUrlShown(!urlShown)}
                    >
                      {urlShown ? (
                        <EyeOff aria-hidden="true" />
                      ) : (
                        <Eye aria-hidden="true" />
                      )}
                    </Button>
                  </div>
                </div>
              ) : (
                <div className="grid min-w-0 gap-3 sm:grid-cols-2">
                  <div className="min-w-0 space-y-1.5 sm:col-span-2">
                    <Label htmlFor={`${prefix}-server`}>
                      {t("catalogSources.accounts.server")}
                    </Label>
                    <Input
                      {...SECRET_INPUT_PROPS}
                      id={`${prefix}-server`}
                      ref={firstCredential}
                      className={FIELD_CLASS}
                      placeholder="https://"
                      autoComplete="off"
                      value={row.server}
                      onChange={(event) =>
                        patch({ server: event.target.value })
                      }
                    />
                  </div>
                  <div className="min-w-0 space-y-1.5">
                    <Label htmlFor={`${prefix}-username`}>
                      {t("auth.username")}
                    </Label>
                    <Input
                      {...SECRET_INPUT_PROPS}
                      id={`${prefix}-username`}
                      className={FIELD_CLASS}
                      autoComplete="off"
                      value={row.username}
                      onChange={(event) =>
                        patch({ username: event.target.value })
                      }
                    />
                  </div>
                  <div className="min-w-0 space-y-1.5">
                    <Label htmlFor={`${prefix}-password`}>
                      {t("auth.password")}
                    </Label>
                    <Input
                      {...SECRET_INPUT_PROPS}
                      id={`${prefix}-password`}
                      className={FIELD_CLASS}
                      type="password"
                      autoComplete="new-password"
                      value={row.password}
                      onChange={(event) =>
                        patch({ password: event.target.value })
                      }
                    />
                  </div>
                </div>
              )}
              {row.saved?.hasUrl ? (
                <Button
                  type="button"
                  variant="outline"
                  className={BUTTON_CLASS}
                  onClick={() => {
                    focusReplace.current = true;
                    setUrlShown(false);
                    patch({
                      ...EMPTY_ACCOUNT_ADDRESS,
                      replacing: false,
                      kind:
                        row.saved?.kind === "FILE"
                          ? "M3U_FILE"
                          : (row.saved?.kind ?? row.kind),
                    });
                  }}
                >
                  {t("label.cancel")}
                </Button>
              ) : null}
            </div>
          )}

          <div className="grid min-w-0 gap-3 sm:grid-cols-[minmax(0,2fr)_minmax(0,1fr)]">
            <div className="min-w-0 space-y-1.5">
              <Label htmlFor={`${prefix}-expires`}>
                {t("catalogSources.accounts.expiration")}
              </Label>
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                <Input
                  id={`${prefix}-expires`}
                  ref={dateRef}
                  type="date"
                  className={`${FIELD_CLASS} max-w-full flex-1 basis-36`}
                  value={row.expiresLocal.split("T")[0]}
                  aria-describedby={past ? `${prefix}-past` : undefined}
                  onChange={(event) =>
                    patch({
                      ...expirationWithDate(row, event.target.value),
                      expiresIncomplete: event.target.validity.badInput,
                    })
                  }
                  onKeyUp={noteIncompleteDate}
                  onBlur={noteIncompleteDate}
                />
                <Input
                  type="time"
                  className={`${FIELD_CLASS} w-auto flex-none`}
                  aria-label={t("script.schedule.time")}
                  disabled={!row.expiresLocal}
                  value={row.expiresLocal.split("T")[1] ?? ""}
                  onChange={(event) =>
                    patch({
                      expiresLocal: expirationWithTime(
                        row.expiresLocal,
                        event.target.value,
                      ),
                    })
                  }
                />
                {row.expiresLocal || row.expiresIncomplete ? (
                  <Button
                    type="button"
                    variant="outline"
                    className={BUTTON_CLASS}
                    aria-label={t("catalogSources.accounts.clearExpiration")}
                    onClick={() => {
                      // The browser keeps a half-typed date until told otherwise.
                      if (dateRef.current) dateRef.current.value = "";
                      dateRef.current?.focus();
                      patch({
                        expiresLocal: "",
                        expiresTime: undefined,
                        expiresIncomplete: false,
                      });
                    }}
                  >
                    {t("label.clear")}
                  </Button>
                ) : null}
              </div>
              <div aria-live="polite">
                {past ? (
                  <p
                    id={`${prefix}-past`}
                    className="text-xs text-[var(--scry-warning-text)]"
                  >
                    {t("catalogSources.accounts.alreadyExpired")}
                  </p>
                ) : null}
              </div>
            </div>
            <div className="min-w-0 space-y-1.5">
              <Label htmlFor={`${prefix}-connections`}>
                {t("catalogSources.accounts.connections")}
              </Label>
              <Input
                id={`${prefix}-connections`}
                type="number"
                min={1}
                max={MAX_ACCOUNT_CONNECTIONS}
                step={1}
                inputMode="numeric"
                className={FIELD_CLASS}
                value={row.connections}
                onChange={(event) => patch({ connections: event.target.value })}
              />
            </div>
          </div>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <Label
              className="flex min-h-11 cursor-pointer gap-2"
              htmlFor={`${prefix}-enabled`}
            >
              <Switch
                id={`${prefix}-enabled`}
                checked={row.enabled}
                onCheckedChange={(enabled) => patch({ enabled })}
              />
              {t("label.enabled")}
            </Label>
            <div className="flex flex-wrap gap-2">
              {row.saved && !row.errorKey && !accountFilePending(row) ? (
                <Button
                  type="button"
                  variant="outline"
                  className={BUTTON_CLASS}
                  aria-expanded
                  aria-describedby={`${prefix}-title`}
                  onClick={() => {
                    focusEdit.current = true;
                    setEditing(false);
                  }}
                >
                  {t("label.close")}
                </Button>
              ) : null}
              <Button
                type="button"
                variant="outline"
                className={BUTTON_CLASS}
                onClick={onRemove}
              >
                {t("label.remove")}
              </Button>
            </div>
          </div>
        </>
      )}
    </section>
  );
}
