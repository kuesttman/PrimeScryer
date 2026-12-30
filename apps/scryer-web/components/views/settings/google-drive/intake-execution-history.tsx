import * as React from "react";
import { useClient } from "urql";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { DecisionTag } from "@/components/common/decision-tag";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { useTranslate } from "@/lib/context/translate-context";
import {
  hasGraphQlErrorCode,
  hasGraphQlErrorReason,
} from "@/lib/graphql/error-message";
import {
  cancelIntakeExecutionMutation,
  closeDivergedIntakeExecutionMutation,
  intakeExecutionEffectsQuery,
  intakeExecutionHistoryQuery,
  intakeExecutionQuery,
  pauseIntakeExecutionMutation,
  resumeIntakeExecutionMutation,
  startIntakeExecutionMutation,
} from "@/lib/graphql/intake";
import { formatByteCount } from "@/lib/utils/byte-size";
import { settleDriveAction } from "@/lib/utils/drive";
import {
  executionControls,
  executionLocations,
  executionPath,
  executionSourcePath,
  executionProgress,
  shouldPollRun,
  type EffectState,
  type ExecutionEffect,
  type ExecutionProgress,
  type ExecutionRun,
  type ExecutionSource,
  type RunState,
} from "@/lib/utils/intake-execution-run";
import { createIntakeRequestGuard } from "@/lib/utils/intake-identification";

import {
  IntakeExecutionError,
  IntakeExecutionLocations,
  IntakeExecutionPager,
  IntakeExecutionReason,
  intakeActionClass,
  formatIntakeCount,
  intakeDialogClass,
  intakeNetwork,
  isExecutionVersionChanged,
  useIntakeExecutionPage,
  useIntakeRunMutation,
} from "./intake-execution-parts";
import { IntakeExecutionUndo } from "./intake-execution-undo";
import {
  PANEL_CLASS,
  PANEL_HEADER_CLASS,
  PANEL_TITLE_CLASS,
} from "./panel-classes";

const runTags = {
  COPYING: { key: "label.saving", symbol: "file", tone: "info" },
  APPROVED: {
    key: "requests.status.approved",
    symbol: "link",
    tone: "positive",
  },
  QUEUED: { key: "jobs.status.queued", symbol: "dash", tone: "neutral" },
  RUNNING: { key: "jobs.status.running", symbol: "move", tone: "info" },
  PAUSED: { key: "jobs.status.paused", symbol: "block", tone: "warning" },
  RECONCILING: {
    key: "intake.archive.checkingDrive",
    symbol: "question",
    tone: "warning",
  },
  DONE: { key: "jobs.status.completed", symbol: "link", tone: "positive" },
  PARTIAL: { key: "intake.archive.partial", symbol: "alert", tone: "warning" },
  FAILED: { key: "jobs.status.failed", symbol: "alert", tone: "negative" },
  CANCELLED: { key: "jobs.status.cancelled", symbol: "block", tone: "neutral" },
  INTERRUPTED: {
    key: "setup.sourceImportState.interrupted",
    symbol: "block",
    tone: "warning",
  },
} as const;

const effectTags = {
  PENDING: {
    key: "move.checkpointState.PENDING",
    symbol: "dash",
    tone: "neutral",
  },
  PREPARED: { key: "label.ready", symbol: "folder", tone: "info" },
  ARMED: {
    key: "intake.archive.checkingDrive",
    symbol: "question",
    tone: "warning",
  },
  SENT_UNPROVED: {
    key: "intake.archive.uncertain",
    symbol: "question",
    tone: "warning",
  },
  DRIVE_CONFIRMED: {
    key: "jobs.status.completed",
    symbol: "link",
    tone: "positive",
  },
  NOT_APPLIED: {
    key: "intake.archive.notMoved",
    symbol: "block",
    tone: "neutral",
  },
  SKIPPED: {
    key: "intake.archive.skipped",
    symbol: "dash",
    tone: "warning",
  },
  DIVERGED: {
    key: "intake.archive.diverged",
    symbol: "alert",
    tone: "negative",
  },
} as const;

const commands = {
  start: [startIntakeExecutionMutation, "intake.archive.startMoves"],
  pause: [pauseIntakeExecutionMutation, "activity.jobs.pause"],
  resume: [resumeIntakeExecutionMutation, "activity.jobs.resume"],
  cancel: [cancelIntakeExecutionMutation, "activity.jobs.cancel"],
  close: [closeDivergedIntakeExecutionMutation, "intake.archive.closeDiverged"],
} as const;

type ViewRun = { id: string; initial?: ExecutionRun };
type HistoryRow = Pick<
  ExecutionRun,
  "id" | "originalExecutionId" | "state" | "createdAt"
> &
  ExecutionSource & {
    progress: Pick<
      ExecutionProgress,
      "counts" | "totalFileCount" | "confirmedFileCount"
    > | null;
  };

function RunTag({ state }: { state: RunState }) {
  const t = useTranslate();
  const { key, ...tag } = runTags[state];
  return <DecisionTag {...tag} label={t(key)} />;
}

function EffectTag({ state, count }: { state: EffectState; count?: number }) {
  const t = useTranslate();
  const { key, ...tag } = effectTags[state];
  return <DecisionTag {...tag} label={t(key)} count={count} />;
}

function RunOrigin({ source }: { source: ExecutionSource }) {
  const t = useTranslate();
  const path = executionSourcePath(source);
  return path ? (
    <p className="w-full wrap-anywhere">
      {t("intake.archive.origin", { path })}
    </p>
  ) : null;
}

function RunProgress({
  progress,
}: {
  progress: NonNullable<HistoryRow["progress"]> &
    Partial<Pick<ExecutionProgress, "totalBytes" | "confirmedBytes">>;
}) {
  const t = useTranslate();
  const { counts, totalBytes, confirmedBytes } = progress;
  const { files, folders, percent } = executionProgress(progress);
  const fileLabel = t("intake.archive.confirmedProgress", {
    confirmed: formatIntakeCount(files.confirmed),
    total: formatIntakeCount(files.total),
  });
  const folderLabel =
    folders.total > 0
      ? t("intake.archive.folderProgress", {
          confirmed: formatIntakeCount(folders.confirmed),
          total: formatIntakeCount(folders.total),
        })
      : null;
  return (
    <div className="w-full min-w-0 space-y-2">
      <p>{fileLabel}</p>
      {folderLabel ? <p>{folderLabel}</p> : null}
      <Progress
        value={percent}
        aria-label={[fileLabel, folderLabel].filter(Boolean).join(". ")}
      />
      {totalBytes != null && confirmedBytes != null ? (
        <p className="text-muted-foreground">
          {t("intake.archive.confirmedBytes", {
            confirmed: formatByteCount(confirmedBytes),
            total: formatByteCount(totalBytes),
          })}
        </p>
      ) : null}
      <p className="text-muted-foreground">{t("intake.archive.statusItems")}</p>
      <div className="flex flex-wrap gap-2">
        {counts.map(({ state, count }) => (
          <EffectTag key={state} state={state} count={count} />
        ))}
      </div>
    </div>
  );
}

function Effects({
  run,
  onUndo,
  onOpen,
}: {
  run: ExecutionRun;
  onUndo?: (group: string) => void;
  onOpen: (id: string) => void;
}) {
  const t = useTranslate();
  const listing = useIntakeExecutionPage<ExecutionEffect>(
    intakeExecutionEffectsQuery,
    { executionId: run.id },
  );
  const previousVersion = React.useRef(run.version);
  React.useEffect(() => {
    if (previousVersion.current === run.version) return;
    previousVersion.current = run.version;
    listing.reload(intakeNetwork);
  }, [listing, run.version]);

  const groupButtons = new Set<string>();
  return (
    <div className="space-y-2">
      <h4 className="font-medium">{t("intake.archive.results")}</h4>
      {listing.pending && !listing.page ? <p>{t("label.loading")}</p> : null}
      {listing.error ? (
        <IntakeExecutionError
          error={listing.error}
          retry={() => listing.reload(intakeNetwork)}
        />
      ) : null}
      {listing.page?.items.length === 0 ? <p>{t("label.none")}</p> : null}
      <ul className="space-y-2">
        {listing.page?.items.map((item) => {
          const groupAction =
            onUndo &&
            !item.createsFolder &&
            !item.undoneByExecutionId &&
            item.state === "DRIVE_CONFIRMED" &&
            !groupButtons.has(item.groupId);
          if (groupAction) groupButtons.add(item.groupId);
          return (
            <li
              key={item.sequence}
              className="min-w-0 space-y-2 rounded-md border p-2"
            >
              <div className="flex flex-wrap gap-2">
                <EffectTag state={item.state} />
                {item.createsFolder ? (
                  <DecisionTag
                    label={t("intake.folder")}
                    symbol="folder"
                    tone="info"
                  />
                ) : null}
              </div>
              <IntakeExecutionLocations
                locations={executionLocations(
                  item,
                  run,
                  !!run.originalExecutionId,
                )}
              />
              <IntakeExecutionReason
                code={item.reason}
                fallback={
                  item.state === "ARMED" || item.state === "SENT_UNPROVED"
                    ? "intake.refusal.execEffectUncertain"
                    : item.state === "SKIPPED"
                      ? "intake.archive.skippedHelp"
                      : item.state === "DIVERGED"
                        ? "intake.refusal.execEffectDiverged"
                        : undefined
                }
              />
              {item.undoneByExecutionId ? (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className={intakeActionClass}
                  onClick={() => onOpen(item.undoneByExecutionId!)}
                >
                  {t("intake.archive.undoRun")}
                </Button>
              ) : null}
              {groupAction ? (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className={intakeActionClass}
                  onClick={() => onUndo(item.groupId)}
                >
                  {t("intake.archive.undoGroup")}
                </Button>
              ) : null}
            </li>
          );
        })}
      </ul>
      <IntakeExecutionPager listing={listing} />
    </div>
  );
}

function ExecutionDetails({
  target,
  writeEnabled,
  onOpen,
  onRun,
  onUndoConfirmed,
}: {
  target: ViewRun;
  writeEnabled: boolean;
  onOpen: (id: string) => void;
  onRun: (run: ExecutionRun) => void;
  onUndoConfirmed: (run: ExecutionRun) => void;
}) {
  const t = useTranslate();
  const client = useClient();
  const [guard] = React.useState(createIntakeRequestGuard);
  const [run, setRun] = React.useState(target.initial);
  const [readError, setReadError] = React.useState<{ error: unknown } | null>(
    null,
  );
  const [failure, setFailure] = React.useState<{ error: unknown } | null>(null);
  const [changed, setChanged] = React.useState(false);
  const [needsRefresh, setNeedsRefresh] = React.useState(false);
  const [confirming, setConfirming] = React.useState<
    "start" | "cancel" | "close" | null
  >(null);
  const [undo, setUndo] = React.useState<{ group: string | null } | null>(null);
  const mutation = useIntakeRunMutation();
  const reading = React.useRef<Promise<void> | null>(null);
  const heading = React.useRef<HTMLHeadingElement>(null);
  const focusHeadingAfterStart = React.useRef(false);

  const read = React.useCallback(() => {
    if (reading.current) return reading.current;
    const current = guard.begin();
    const pending = (async () => {
      const result = await settleDriveAction<ExecutionRun>(
        () =>
          client
            .query(intakeExecutionQuery, { id: target.id }, intakeNetwork)
            .toPromise(),
        "run",
      );
      if (!current()) return;
      if (result.ok) {
        setRun(result.value);
        onRun(result.value);
        setNeedsRefresh(false);
        setReadError(null);
      } else {
        setReadError({ error: result.error });
      }
    })().finally(() => {
      if (reading.current === pending) reading.current = null;
    });
    reading.current = pending;
    return pending;
  }, [client, guard, onRun, target.id]);

  React.useEffect(() => {
    heading.current?.focus();
    if (
      !target.initial ||
      (target.initial.state === "APPROVED" &&
        (!target.initial.progress || !target.initial.discardPath))
    ) {
      void read();
    }
    return () => {
      guard.invalidate();
      reading.current = null;
    };
  }, [guard, read, target.initial]);

  const inaccessible =
    hasGraphQlErrorCode(readError?.error, "UNAUTHORIZED") ||
    hasGraphQlErrorCode(readError?.error, "AUTHENTICATION_REQUIRED") ||
    hasGraphQlErrorCode(readError?.error, "REAUTHENTICATION_REQUIRED") ||
    hasGraphQlErrorReason(
      readError?.error,
      "INTAKE_EXEC_NOT_FOUND",
      "VALIDATION_ERROR",
    );
  const state = run?.state;
  const active = shouldPollRun(state) && !inaccessible;
  const lock = mutation.lock;
  React.useEffect(() => {
    if (!active) return;
    let interval: number | undefined;
    function refresh() {
      if (
        !lock.current &&
        shouldPollRun(state, document.visibilityState === "visible")
      )
        void read();
    }
    function updateInterval() {
      window.clearInterval(interval);
      interval = undefined;
      if (shouldPollRun(state, document.visibilityState === "visible")) {
        interval = window.setInterval(refresh, 5_000);
      }
    }
    function visibilityChanged() {
      updateInterval();
      refresh();
    }
    updateInterval();
    document.addEventListener("visibilitychange", visibilityChanged);
    return () => {
      window.clearInterval(interval);
      document.removeEventListener("visibilitychange", visibilityChanged);
    };
  }, [active, lock, read, state]);

  const controls = run && !inaccessible ? executionControls(run) : [];
  const mayUndo = controls.includes("undo");
  const canAct = !mutation.busy && !needsRefresh && !readError;
  const startDescription = run?.progress
    ? run.originalExecutionId
      ? t("intake.archive.returnFiles", {
          count: run.progress.totalFileCount,
          files: formatIntakeCount(run.progress.totalFileCount),
        })
      : run.discardPath
        ? t("intake.archive.moveFiles", {
            count: run.progress.totalFileCount,
            files: formatIntakeCount(run.progress.totalFileCount),
            size:
              run.progress.totalBytes == null
                ? t("label.unknown")
                : formatByteCount(run.progress.totalBytes),
            path: executionPath(run.sourceDriveName, run.discardPath),
          })
        : null
    : null;
  function control(command: keyof typeof commands) {
    if (
      lock.current ||
      !run ||
      !canAct ||
      !controls.includes(command) ||
      (!writeEnabled && (command === "start" || command === "resume")) ||
      (command === "start" && (confirming !== "start" || !startDescription))
    )
      return;
    guard.invalidate();
    reading.current = null;
    setFailure(null);
    setChanged(false);
    void mutation.send(
      commands[command][0],
      { executionId: run.id, expectedVersion: run.version },
      async (result) => {
        if (result.ok) {
          if (command === "start") focusHeadingAfterStart.current = true;
          setRun(result.value);
          onRun(result.value);
          setConfirming(null);
        } else if (isExecutionVersionChanged(result.error)) {
          if (command === "start") focusHeadingAfterStart.current = true;
          setConfirming(null);
          setChanged(true);
          setNeedsRefresh(true);
          await read();
        } else {
          setFailure({ error: result.error });
        }
      },
      command === "start" ? [command, run.id, run.version] : undefined,
    );
  }

  return (
    <section className="space-y-3 border-t p-3">
      <h3
        ref={heading}
        tabIndex={-1}
        className="wrap-anywhere font-semibold focus-visible:outline-2 focus-visible:outline-ring"
      >
        {t(
          run?.originalExecutionId
            ? "intake.archive.undoRun"
            : "intake.archive.executionTitle",
        )}
      </h3>
      <span role="status" className="sr-only">
        {run && !inaccessible ? t(runTags[run.state].key) : ""}
      </span>
      {!run && !readError ? <p>{t("label.loading")}</p> : null}
      {readError ? (
        <IntakeExecutionError
          error={readError.error}
          retry={() => void read()}
        />
      ) : null}
      {run && !inaccessible ? (
        <>
          <div className="flex flex-wrap items-center gap-2">
            <RunTag state={run.state} />
            <time dateTime={run.createdAt}>
              {new Date(run.createdAt).toLocaleString()}
            </time>
            {!run.progress ? (
              <span>
                {t("intake.archive.recorded", {
                  count: formatIntakeCount(run.effectCount),
                })}
              </span>
            ) : null}
          </div>
          <RunOrigin source={run} />
          {run.progress ? <RunProgress progress={run.progress} /> : null}
          {run.originalExecutionId ? (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className={intakeActionClass}
              onClick={() => onOpen(run.originalExecutionId!)}
            >
              {t("intake.archive.originalRun")}
            </Button>
          ) : null}
          <IntakeExecutionReason code={run.reason} />
          {!writeEnabled &&
          controls.some(
            (command) =>
              command === "start" || command === "resume" || command === "undo",
          ) ? (
            <p className="text-muted-foreground">
              {t("intake.archive.writeHelp", {
                accounts: t("drive.accounts.title"),
                action: t("drive.write.enable"),
              })}
            </p>
          ) : null}
          {changed ? (
            <p role="status">{t("intake.archive.versionChanged")}</p>
          ) : null}
          {mutation.busy ? <p role="status">{t("label.saving")}</p> : null}
          {!confirming && failure ? (
            <IntakeExecutionError error={failure.error} mutation />
          ) : null}
          <div className="flex flex-wrap gap-2">
            {controls.map((command) => {
              if (command === "undo") {
                return (
                  <Button
                    key={command}
                    type="button"
                    variant="outline"
                    size="sm"
                    className={intakeActionClass}
                    disabled={!canAct}
                    onClick={() => setUndo({ group: null })}
                  >
                    {t("intake.archive.undoBatch")}
                  </Button>
                );
              }
              return (
                <Button
                  key={command}
                  type="button"
                  variant={command === "start" ? "default" : "outline"}
                  size="sm"
                  className={intakeActionClass}
                  disabled={
                    !canAct ||
                    (!writeEnabled &&
                      (command === "start" || command === "resume")) ||
                    (command === "start" && !startDescription)
                  }
                  onClick={() => {
                    if (
                      command === "start" ||
                      command === "close" ||
                      command === "cancel"
                    ) {
                      setFailure(null);
                      setConfirming(command);
                    } else control(command);
                  }}
                >
                  {t(commands[command][1])}
                </Button>
              );
            })}
            {!active ? (
              <Button
                type="button"
                variant="outline"
                size="sm"
                className={intakeActionClass}
                disabled={mutation.busy}
                onClick={() => void read()}
              >
                {t("label.refresh")}
              </Button>
            ) : null}
          </div>
          {run.state !== "COPYING" && run.state !== "INTERRUPTED" ? (
            <Effects
              run={run}
              onUndo={
                mayUndo && canAct ? (group) => setUndo({ group }) : undefined
              }
              onOpen={onOpen}
            />
          ) : null}
        </>
      ) : null}
      {confirming ? (
        <ConfirmDialog
          contentClassName={intakeDialogClass}
          open
          title={t(commands[confirming][1])}
          description={
            confirming === "start"
              ? (startDescription ?? "")
              : t(
                  confirming === "close"
                    ? "intake.archive.closeHelp"
                    : "intake.archive.cancelHelp",
                )
          }
          confirmLabel={t(commands[confirming][1])}
          cancelLabel={t("label.close")}
          confirmButtonVariant="default"
          confirmDisabled={
            !canAct ||
            !controls.includes(confirming) ||
            (confirming === "start" && !startDescription)
          }
          onCloseAutoFocus={(event) => {
            if (!focusHeadingAfterStart.current) return;
            focusHeadingAfterStart.current = false;
            event.preventDefault();
            heading.current?.focus();
          }}
          isBusy={mutation.busy}
          onConfirm={() => control(confirming)}
          onCancel={() => {
            if (!lock.current) setConfirming(null);
          }}
        >
          {failure ? (
            <IntakeExecutionError error={failure.error} mutation />
          ) : null}
        </ConfirmDialog>
      ) : null}
      {undo && run ? (
        <IntakeExecutionUndo
          run={run}
          groupId={undo.group}
          writeEnabled={writeEnabled}
          onClose={() => setUndo(null)}
          onConfirmed={onUndoConfirmed}
        />
      ) : null}
    </section>
  );
}

export function IntakeExecutionHistory({
  selected,
  writeEnabled,
  onSelect,
}: {
  selected: ViewRun | null;
  writeEnabled: boolean;
  onSelect: (target: ViewRun) => void;
}) {
  const t = useTranslate();
  const [opened, setOpened] = React.useState(false);
  const [detailRun, setDetailRun] = React.useState<ExecutionRun>();
  const visibleRun =
    selected?.id === detailRun?.id ? detailRun : selected?.initial;
  const listing = useIntakeExecutionPage<HistoryRow>(
    intakeExecutionHistoryQuery,
    {},
    !opened,
  );
  const { reload } = listing;

  return (
    <section className={PANEL_CLASS} aria-label={t("intake.archive.history")}>
      <details
        open={opened}
        onToggle={(event) => setOpened(event.currentTarget.open)}
      >
        <summary
          className={`${PANEL_HEADER_CLASS} ${PANEL_TITLE_CLASS} cursor-pointer rounded-md focus-visible:ring-2 focus-visible:ring-ring`}
        >
          {t("intake.archive.history")}
        </summary>
        <div className="space-y-2 p-3">
          {listing.pending && !listing.page ? (
            <p>{t("label.loading")}</p>
          ) : null}
          {listing.error ? (
            <IntakeExecutionError
              error={listing.error}
              retry={() => reload(intakeNetwork)}
            />
          ) : null}
          {listing.page?.items.length === 0 ? <p>{t("label.none")}</p> : null}
          {listing.page ? (
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => reload(intakeNetwork)}
            >
              {t("label.refresh")}
            </Button>
          ) : null}
          <ul className="space-y-2">
            {listing.page?.items.map((stored) => {
              const row = visibleRun?.id === stored.id ? visibleRun : stored;
              return (
                <li
                  key={row.id}
                  className="flex flex-wrap items-center gap-2 rounded-md border p-2"
                >
                  <time dateTime={row.createdAt}>
                    {new Date(row.createdAt).toLocaleString()}
                  </time>
                  <RunTag state={row.state} />
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    className={intakeActionClass}
                    aria-current={selected?.id === row.id ? "true" : undefined}
                    onClick={() => onSelect({ id: row.id })}
                  >
                    {t(
                      row.originalExecutionId
                        ? "intake.archive.undoRun"
                        : "intake.archive.execution",
                    )}
                  </Button>
                  <RunOrigin source={row} />
                  {row.progress ? (
                    <RunProgress progress={row.progress} />
                  ) : null}
                </li>
              );
            })}
          </ul>
          <IntakeExecutionPager listing={listing} />
        </div>
      </details>
      {selected ? (
        <ExecutionDetails
          key={selected.id}
          target={selected}
          writeEnabled={writeEnabled}
          onOpen={(id) => onSelect({ id })}
          onRun={setDetailRun}
          onUndoConfirmed={(run) => {
            onSelect({ id: run.id, initial: run });
            if (opened) listing.first();
          }}
        />
      ) : null}
    </section>
  );
}
