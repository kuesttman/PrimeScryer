import * as React from "react";
import { useClient, useQuery } from "urql";

import { DecisionTag } from "@/components/common/decision-tag";
import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import { graphQlErrorExtension } from "@/lib/graphql/error-message";
import {
  intakeDiscardPathQuery,
  intakeExecutionPreviewQuery,
  intakeLibraryDriveBindingSummaryQuery,
  startIntakeExecutionPreviewMutation,
} from "@/lib/graphql/intake";
import { useBackoffPoller } from "@/lib/hooks/use-backoff-poller";
import { settleDriveAction, type DriveRoot } from "@/lib/utils/drive";
import {
  executionErrorMessage,
  executionErrorState,
  executionReviewButtonKey,
  executionReviewState,
  executionStatusKey,
  shouldPollExecution,
  type ExecutionPreview,
} from "@/lib/utils/intake-execution-review";
import { createIntakeRequestGuard } from "@/lib/utils/intake-identification";
import type { ExecutionRun } from "@/lib/utils/intake-execution-run";
import { intakeReasonKey } from "@/lib/utils/intake-refusal-keys";

import { intakeNetwork } from "./intake-execution-parts";
import {
  IntakeExecutionSetup,
  type DiscardPath,
  type IntakeExecutionSetupHandle,
  type LibraryBindingSummary,
} from "./intake-execution-setup";
import { IntakeExecutionResults } from "./intake-execution-results";

const pollDelays = [1_000, 2_000, 4_000, 8_000];

export function IntakeExecutionReview({
  batchId,
  revision,
  planVersion,
  sourceFolder,
  sourceFolderPath,
  drive,
  writeEnabled,
  onApproved,
  roots,
  onPlanRefresh,
}: {
  batchId: string;
  revision: number;
  planVersion: number;
  sourceFolder: string;
  sourceFolderPath: string | null;
  drive: DriveRoot;
  writeEnabled: boolean;
  onApproved: (run: ExecutionRun) => void;
  roots: DriveRoot[];
  onPlanRefresh: () => void;
}) {
  const t = useTranslate();
  const client = useClient();
  const id = React.useId();
  const setup = React.useRef<IntakeExecutionSetupHandle>(null);
  const [summaryResult, refreshSummary] = useQuery<{
    page: { summary: LibraryBindingSummary };
  }>({
    query: intakeLibraryDriveBindingSummaryQuery,
    variables: { driveId: drive.driveId },
    ...intakeNetwork,
  });
  const summary = summaryResult.error
    ? undefined
    : summaryResult.data?.page.summary;
  const bindingState = summaryResult.fetching
    ? "loading"
    : summary?.pending === 0
      ? "ready"
      : "required";
  const [discardResult, refreshDiscard] = useQuery<{ discard: DiscardPath }>({
    query: intakeDiscardPathQuery,
    variables: { driveId: drive.driveId },
    ...intakeNetwork,
  });
  const [savedDiscard, setSavedDiscard] = React.useState<DiscardPath>();
  const readDiscard = discardResult.error
    ? undefined
    : discardResult.data?.discard;
  const discard =
    readDiscard && savedDiscard && savedDiscard.version > readDiscard.version
      ? savedDiscard
      : readDiscard;
  const heading = React.useRef<HTMLHeadingElement>(null);
  const results = React.useRef<HTMLDivElement>(null);
  const requestId = React.useRef<string | null>(null);
  const [guard] = React.useState(createIntakeRequestGuard);
  const [preview, setPreview] = React.useState<ExecutionPreview | null>(null);
  const [starting, setStarting] = React.useState(false);
  const startLock = React.useRef(false);
  const [error, setError] = React.useState<{ value: unknown } | null>(null);
  const [deadlineReached, setDeadlineReached] = React.useState<string | null>(
    null,
  );

  const focusHeadingFromResults = React.useCallback(() => {
    if (results.current?.contains(document.activeElement)) {
      heading.current?.focus();
    }
  }, []);

  React.useEffect(() => () => guard.invalidate(), [guard]);
  React.useEffect(() => {
    if (!preview) return;
    const { id, expiresAt } = preview;
    const timer = window.setTimeout(
      () => {
        focusHeadingFromResults();
        setDeadlineReached(id);
      },
      Math.max(0, Date.parse(expiresAt) - Date.now()),
    );
    return () => window.clearTimeout(timer);
  }, [focusHeadingFromResults, preview]);

  const readPreview = React.useCallback(
    async (previewId: string) => {
      const result = await client
        .query<{ preview: ExecutionPreview }>(
          intakeExecutionPreviewQuery,
          { previewId },
          { requestPolicy: "network-only" },
        )
        .toPromise();
      if (result.error || !result.data) throw result.error;
      return result.data.preview;
    },
    [client],
  );

  const poller = useBackoffPoller(pollDelays, async () => {
    if (!preview || !shouldPollExecution(preview, Date.now())) return false;
    const current = guard.begin();
    try {
      const next = await readPreview(preview.id);
      if (!current()) return false;
      setError(null);
      // Keep progress and the current results mounted across unchanged status reads.
      if (next.state !== preview.state) setPreview(next);
      return shouldPollExecution(next, Date.now());
    } catch (cause) {
      if (!current()) return false;
      setError({ value: cause });
      return shouldPollExecution(preview, Date.now(), cause);
    }
  });

  async function start() {
    if (startLock.current) return;
    startLock.current = true;
    poller.stop();
    const current = guard.begin();
    heading.current?.focus();
    setStarting(true);
    setError(null);
    requestId.current ??= Array.from(
      crypto.getRandomValues(new Uint8Array(16)),
      (byte) => byte.toString(16).padStart(2, "0"),
    ).join("");
    const result = await settleDriveAction(
      () =>
        client
          .mutation<{ preview: ExecutionPreview }>(
            startIntakeExecutionPreviewMutation,
            {
              batchId,
              expectedInventoryRevision: revision,
              expectedPlanVersion: planVersion,
              requestId: requestId.current,
            },
          )
          .toPromise(),
      "preview",
    );
    startLock.current = false;
    if (!current()) return;
    setStarting(false);
    if (!result.ok) {
      if (executionErrorState(result.error) === "expired")
        requestId.current = null;
      setError({ value: result.error });
      return;
    }
    requestId.current = null;
    setPreview(result.value);
    if (result.value.state === "BUILDING") poller.restart();
  }

  const acceptUnavailable = React.useCallback(
    (cause: unknown) => {
      const unavailable = executionErrorState(cause);
      if (unavailable === "STALE" || unavailable === "expired") {
        focusHeadingFromResults();
        setError({ value: cause });
      }
    },
    [focusHeadingFromResults],
  );

  function updatePreview(next: ExecutionPreview) {
    if (executionReviewState(next, Date.now()) !== "READY") {
      focusHeadingFromResults();
    }
    setPreview(next);
  }

  function scopeChanged() {
    if (!preview && !startLock.current) return;
    poller.stop();
    guard.invalidate();
    requestId.current = null;
    setStarting(false);
    setError(null);
    setPreview((current) => current && { ...current, state: "STALE" });
  }

  function retry() {
    if (preview?.state === "BUILDING" && state === "blocked") {
      heading.current?.focus();
      setError(null);
      poller.restart();
      return;
    }
    void start();
  }

  const problem = executionErrorState(error?.value);
  const reviewState = executionReviewState(
    preview,
    preview && preview.id === deadlineReached ? Infinity : 0,
  );
  const state =
    problem === "STALE" ||
    problem === "expired" ||
    (problem === "blocked" && reviewState !== "expired")
      ? problem
      : reviewState;
  const displayedState = starting ? "BUILDING" : state;
  const status = executionStatusKey(displayedState);
  const buttonKey = executionReviewButtonKey(displayedState, !!preview);
  const reason = preview?.reason && intakeReasonKey(preview.reason);
  const planChanged = [
    "INTAKE_PLAN_VERSION",
    "INTAKE_PLAN_STATE",
    "INTAKE_BATCH_REVISION",
  ].includes(
    graphQlErrorExtension(error?.value, "VALIDATION_ERROR", "reason") ?? "",
  );
  return (
    <section aria-labelledby={id} className="min-w-0 space-y-3 border-t pt-3">
      <IntakeExecutionSetup
        key={drive.driveId}
        ref={setup}
        drive={drive}
        summary={summary}
        summaryError={summaryResult.error}
        refreshSummary={() => refreshSummary(intakeNetwork)}
        writeEnabled={writeEnabled}
        discard={discard}
        discardError={discardResult.error}
        refreshDiscard={() => refreshDiscard(intakeNetwork)}
        onDiscard={setSavedDiscard}
        onChange={scopeChanged}
      />
      <h5 id={id} ref={heading} tabIndex={-1} className="font-semibold">
        {t("intake.execution.review")}
      </h5>
      <p className="text-sm text-muted-foreground">
        {t("intake.execution.readOnly")}
      </p>
      <div
        role="status"
        className={status ? "text-sm text-muted-foreground" : "sr-only"}
      >
        {status &&
        (displayedState === "READY" || displayedState === "SEALED") ? (
          <DecisionTag
            label={t(status)}
            symbol={displayedState === "READY" ? "folder" : "link"}
            tone={displayedState === "READY" ? "info" : "positive"}
          />
        ) : status ? (
          t(status)
        ) : (
          ""
        )}
      </div>
      {state === "FAILED" && reason ? (
        <p className="text-sm">{t(reason)}</p>
      ) : null}
      {error && problem !== "STALE" && problem !== "expired" ? (
        <p role="alert" className="text-sm text-[var(--scry-danger-text)]">
          {executionErrorMessage(error.value, t)}
        </p>
      ) : null}
      {buttonKey ? (
        <Button
          type="button"
          size="sm"
          variant="outline"
          onClick={planChanged ? onPlanRefresh : retry}
        >
          {t(planChanged ? "label.refresh" : buttonKey)}
        </Button>
      ) : null}
      {preview && !starting && state === "READY" ? (
        <IntakeExecutionResults
          key={preview.id}
          ref={results}
          preview={preview}
          readPreview={readPreview}
          onPreview={updatePreview}
          onUnavailable={acceptUnavailable}
          onPageChange={focusHeadingFromResults}
          sourceFolder={sourceFolder}
          sourceFolderPath={sourceFolderPath}
          sourceDrive={drive.driveName}
          openSetup={() => setup.current?.open()}
          bindingState={bindingState}
          discardPath={discard?.path}
          planVersion={planVersion}
          writeEnabled={writeEnabled}
          onApproved={(run) => {
            setPreview({ ...preview, state: "SEALED" });
            onApproved(run);
          }}
          roots={roots}
        />
      ) : null}
    </section>
  );
}
