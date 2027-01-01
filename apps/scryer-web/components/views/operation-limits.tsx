import { useEffect, useId, useRef, useState, type ComponentProps } from "react";
import { Clock, Gauge, HardDrive, Plus, Trash2 } from "lucide-react";
import { Panel } from "@/components/common/panel";
import { Button } from "@/components/ui/button";
import { Input, integerInputProps } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { DriveUsage } from "./operation-servers";
import { useTranslate } from "@/lib/context/translate-context";
import { jobRunErrorMessage } from "@/lib/utils/activity-jobs";
import {
  bandwidthServers,
  limitsDraft,
  limitsInput,
  pauseErrors,
  pauseSegments,
  validCap,
  WEEK,
  type Limits,
  type LimitsDraft,
  type PauseWindow,
  type ServerData,
} from "@/lib/utils/operation-servers";

function Field({
  label,
  error,
  ...props
}: ComponentProps<typeof Input> & { label: string; error?: string }) {
  const id = useId();
  return (
    <div className="min-w-0 space-y-1">
      <label className="block font-medium" htmlFor={id}>
        {label}
      </label>
      <Input
        id={id}
        className="h-11"
        {...props}
        aria-invalid={!!error}
        aria-describedby={error ? id + "-error" : undefined}
      />
      {error && (
        <p
          id={id + "-error"}
          className="text-sm text-[var(--scry-danger-text)]"
        >
          {error}
        </p>
      )}
    </div>
  );
}

function PauseEditor({
  pause,
  change,
  remove,
  list,
}: {
  pause: PauseWindow;
  change: (patch: Partial<PauseWindow>) => void;
  remove: () => void;
  list: string;
}) {
  const t = useTranslate();
  const errors = pauseErrors(pause);
  const invalid = t("operations.invalidWindow");
  const daysError = useId();
  return (
    <li className="space-y-3 p-4">
      <div className="flex items-center justify-between gap-3">
        <label className="flex min-h-11 items-center gap-2 font-medium">
          {/* The page enlarges every button on phones; the label is the touch area. */}
          <Switch
            className="h-6! min-h-0! w-11! min-w-0!"
            checked={pause.enabled}
            onCheckedChange={(enabled) => change({ enabled })}
          />
          {t("label.enabled")}
        </label>
        <Button
          type="button"
          variant="ghost"
          size="icon"
          className="max-sm:size-11"
          aria-label={t("label.remove") + " " + pause.name}
          title={t("label.remove")}
          onClick={remove}
        >
          <Trash2 />
        </Button>
      </div>
      <div className="grid gap-3 sm:grid-cols-2">
        <Field
          label={t("label.name")}
          value={pause.name}
          error={errors.name ? t("operations.invalidPauseName") : undefined}
          onChange={(e) => change({ name: e.target.value })}
        />
        <Field
          label={t("label.type")}
          value={pause.kind ?? ""}
          list={list}
          placeholder={t("label.all")}
          error={errors.kind ? t("operations.refusal.kind") : undefined}
          onChange={(e) => change({ kind: e.target.value || null })}
        />
      </div>
      <fieldset>
        <legend className="mb-1 font-medium">
          {t("script.schedule.days")}
        </legend>
        <div className="grid grid-cols-7 gap-0.5 sm:flex sm:flex-wrap sm:gap-1">
          {WEEK.map((day) => {
            const selected = pause.days.includes(day);
            return (
              <Button
                type="button"
                key={day}
                variant={selected ? "default" : "outline"}
                className="min-h-11 min-w-0 px-0 sm:min-w-11 sm:px-2"
                aria-invalid={errors.days}
                aria-describedby={errors.days ? daysError : undefined}
                aria-pressed={selected}
                onClick={() =>
                  change({
                    days: selected
                      ? pause.days.filter((d) => d !== day)
                      : [...pause.days, day],
                  })
                }
              >
                {t(`script.schedule.day.${day.toLowerCase()}`)}
              </Button>
            );
          })}
        </div>
        {errors.days && (
          <p id={daysError} className="text-[var(--scry-danger-text)]">
            {invalid}
          </p>
        )}
      </fieldset>
      <div className="grid grid-cols-2 gap-3">
        <Field
          label={t("mediaInfo.colStart")}
          type="time"
          value={pause.from}
          error={errors.from ? invalid : undefined}
          onChange={(e) => change({ from: e.target.value })}
        />
        <Field
          label={t("mediaInfo.colEnd")}
          type="time"
          value={pause.until}
          error={errors.until ? invalid : undefined}
          onChange={(e) => change({ until: e.target.value })}
        />
      </div>
      <div aria-hidden>
        <div className="relative h-2 overflow-hidden rounded-full bg-muted">
          {pauseSegments(pause).map(([a, b]) => (
            <span
              key={a}
              className={`absolute inset-y-0 ${pause.enabled ? "bg-primary" : "bg-muted-foreground"}`}
              style={{ left: `${a / 14.4}%`, width: `${(b - a) / 14.4}%` }}
            />
          ))}
        </div>
        <div className="mt-1 flex justify-between text-xs text-muted-foreground tabular-nums">
          {[0, 6, 12, 18, 24].map((h) => (
            <span key={h}>{h}:00</span>
          ))}
        </div>
      </div>
    </li>
  );
}

export function OperationLimits({
  data,
  limits,
  save,
  saving,
}: {
  data: ServerData;
  limits: Limits;
  save: (input: Limits) => Promise<unknown>;
  saving: boolean;
}) {
  const t = useTranslate();
  const list = useId();
  const [changes, setChanges] = useState<LimitsDraft | null>(null);
  const [failure, setFailure] = useState<unknown>();
  const [saved, setSaved] = useState(false);
  // Saving, discarding and removing take the focused control away.
  const nextFocus = useRef<HTMLElement | null>(null);
  const statusRef = useRef<HTMLSpanElement>(null);
  const quotaTitle = useRef<HTMLSpanElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const saveButton = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (saving) return;
    nextFocus.current?.focus();
    nextFocus.current = null;
  });
  const draft = changes ?? limitsDraft(limits);
  const update = (patch: Partial<LimitsDraft>) => {
    setChanges({ ...draft, ...patch });
    setFailure(null);
    setSaved(false);
  };
  // A server that drops out of a refresh keeps its field while it has a cap.
  const servers = bandwidthServers(data.externalServers, [
    ...limits.bandwidth,
    ...Array.from(draft.caps)
      .filter(([, value]) => value)
      .map(([serverId]) => ({ serverId, mbps: 0 })),
  ]);
  const kinds = new Set(data.externalDriveUsage.byKind.map((k) => k.kind));
  for (const server of data.externalServers)
    for (const run of server.activeRuns)
      if (run.externalWork) kinds.add(run.externalWork.kind);
  const input = limitsInput(draft);
  const dirty =
    changes &&
    JSON.stringify(input) !== JSON.stringify(limitsInput(limitsDraft(limits)));
  const unlimited = t("lists.detail.noCap");
  const tooMany = Array.from(draft.caps.values()).filter(Boolean).length > 64;
  return (
    <form
      // Keeps a control reached with Tab above the sticky bar.
      className="space-y-4 text-sm [&_:is(button,input)]:scroll-mb-40 sm:[&_:is(button,input)]:scroll-mb-24"
      noValidate
      onSubmit={async (event) => {
        event.preventDefault();
        if (!dirty || saving) return;
        if (!input) {
          event.currentTarget
            .querySelector<HTMLElement>('[aria-invalid="true"]')
            ?.focus();
          return;
        }
        const error = await save(input);
        if (error) {
          setFailure(error);
          nextFocus.current = saveButton.current;
        } else {
          nextFocus.current = statusRef.current;
          setChanges(null);
          setSaved(true);
          setFailure(null);
        }
      }}
    >
      <fieldset
        disabled={saving}
        className="grid min-w-0 items-start gap-4 xl:grid-cols-[minmax(0,1fr)_minmax(0,1.25fr)]"
      >
        <div className="min-w-0 space-y-4">
          <Panel
            title={
              <span
                ref={quotaTitle}
                tabIndex={-1}
                className="flex scroll-mt-24 items-center gap-2 rounded-sm focus-visible:outline-2 focus-visible:outline-primary"
              >
                <HardDrive className="size-4" />
                {t("operations.quota")}
              </span>
            }
            bodyClassName="space-y-4"
          >
            <DriveUsage
              usage={data.externalDriveUsage}
              quota={limits.driveQuotaGb}
            />
            <Field
              {...integerInputProps}
              label={t("dashboard.columnQuota") + " (GB)"}
              placeholder={unlimited}
              value={draft.quota}
              error={
                !validCap(draft.quota)
                  ? t("operations.invalidQuota")
                  : undefined
              }
              onChange={(e) => update({ quota: e.target.value })}
            />
            <fieldset className="flex flex-wrap gap-x-5">
              <legend className="font-medium">
                {t("operations.quotaAction")}
              </legend>
              {(["PAUSE", "WARN"] as const).map((action) => (
                <label
                  key={action}
                  className="flex min-h-11 items-center gap-2"
                >
                  <input
                    type="radio"
                    name="quota-action"
                    className="size-4 accent-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
                    checked={draft.action === action}
                    onChange={() => update({ action })}
                  />
                  {t(
                    action === "PAUSE"
                      ? "operations.pauseUploads"
                      : "operations.warnOnly",
                  )}
                </label>
              ))}
            </fieldset>
          </Panel>
          <Panel
            title={
              <>
                <Gauge className="size-4" />
                {t("operations.bandwidthCap")} (Mbps)
              </>
            }
            bodyClassName="space-y-3"
          >
            {!servers.length && <p>{t("operations.noServers")}</p>}
            {servers.map(([id, name]) => {
              const value = draft.caps.get(id) ?? "";
              return (
                <Field
                  key={id}
                  {...integerInputProps}
                  label={name}
                  value={value}
                  placeholder={unlimited}
                  error={
                    !validCap(value) || (tooMany && value)
                      ? t("operations.invalidBandwidth")
                      : undefined
                  }
                  onChange={(e) =>
                    update({
                      caps: new Map(draft.caps).set(id, e.target.value),
                    })
                  }
                />
              );
            })}
          </Panel>
        </div>
        <Panel
          flush
          title={
            <>
              <Clock className="size-4" />
              {t("operations.pauses")}
            </>
          }
          description={t("operations.localTime")}
          actions={
            <Button
              ref={addButton}
              type="button"
              variant="outline"
              className="max-sm:min-h-11"
              disabled={draft.pauses.length >= 64}
              onClick={() =>
                update({
                  pauses: [
                    ...draft.pauses,
                    {
                      name:
                        t("activity.jobs.pause") +
                        " " +
                        (draft.pauses.length + 1),
                      enabled: true,
                      days: [...WEEK],
                      from: "18:00",
                      until: "22:00",
                      kind: null,
                    },
                  ],
                })
              }
            >
              <Plus />
              {t("label.add")}
            </Button>
          }
        >
          <datalist id={list}>
            {Array.from(kinds, (kind) => (
              <option key={kind} value={kind} />
            ))}
          </datalist>
          {!draft.pauses.length && (
            <p className="p-4 text-muted-foreground">
              {t("operations.noPauses")}
            </p>
          )}
          <ul className="divide-y">
            {draft.pauses.map((pause, index) => (
              <PauseEditor
                key={index}
                pause={pause}
                list={list}
                remove={() => {
                  nextFocus.current = addButton.current;
                  update({
                    pauses: draft.pauses.filter((_, i) => index !== i),
                  });
                }}
                change={(patch) =>
                  update({
                    pauses: draft.pauses.map((value, i) =>
                      index === i ? { ...value, ...patch } : value,
                    ),
                  })
                }
              />
            ))}
          </ul>
        </Panel>
      </fieldset>
      {(dirty || saved) && (
        <div className="sticky bottom-3 z-20 flex flex-wrap items-center gap-2 rounded-xl border bg-card p-3 shadow-lg max-sm:bottom-20 max-sm:gap-1 max-sm:p-2">
          <span
            ref={statusRef}
            tabIndex={-1}
            role="status"
            className="mr-auto min-w-0 flex-1 rounded-sm font-medium focus-visible:outline-2 focus-visible:outline-primary max-sm:text-xs"
          >
            {t(dirty ? "settings.libraryUnsavedChanges" : "setup.saved")}
          </span>
          {dirty && (
            <>
              <Button
                type="button"
                variant="ghost"
                className="max-sm:min-h-11 max-sm:px-2"
                disabled={saving}
                onClick={() => {
                  nextFocus.current = quotaTitle.current;
                  setChanges(null);
                  setFailure(null);
                }}
              >
                {t("label.discard")}
              </Button>
              <Button
                ref={saveButton}
                type="submit"
                className="max-sm:min-h-11 max-sm:px-3"
                disabled={saving}
              >
                {t(saving ? "label.saving" : "label.save")}
              </Button>
            </>
          )}
          {!!failure && (
            <p role="alert" className="w-full text-[var(--scry-danger-text)]">
              {jobRunErrorMessage(failure, t, t("error.fallback.failedToSave"))}
            </p>
          )}
        </div>
      )}
    </form>
  );
}
