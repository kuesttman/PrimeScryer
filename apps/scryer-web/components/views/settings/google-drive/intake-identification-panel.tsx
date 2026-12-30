import * as React from "react";
import { useClient } from "urql";

import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import {
  ERROR_REASON_KEYS,
  hasGraphQlErrorReason,
  userFacingGraphQlErrorMessage,
} from "@/lib/graphql/error-message";
import {
  intakePlanQuery,
  resolveIntakeGroupMutation,
  resumeIntakeIdentificationMutation,
  startIntakeIdentificationMutation,
} from "@/lib/graphql/intake";
import { useBackoffPoller } from "@/lib/hooks/use-backoff-poller";
import { type DriveRoot, settleDriveAction } from "@/lib/utils/drive";
import { DRIVE_REFUSAL_KEYS } from "@/lib/utils/drive-refusal-keys";
import {
  createIntakeRequestGuard,
  type GroupRestore,
  intakeCorrectionRefresh,
  type IntakeGroup,
  type IntakeGroupCorrection,
  type IntakePlan,
  type IntakeRoute,
} from "@/lib/utils/intake-identification";
import type { ExecutionRun } from "@/lib/utils/intake-execution-run";
import { intakeReasonKey } from "@/lib/utils/intake-refusal-keys";

import { IntakeExecutionReview } from "./intake-execution-review";
import { IntakeGroupCorrectionDialog } from "./intake-group-correction";
import { IntakePlanDestinations } from "./intake-plan-destinations";
import { IntakePlanResults } from "./intake-plan-results";

const pollDelays = [0, 1_000, 2_000, 4_000, 8_000];
const commands = {
  start: [startIntakeIdentificationMutation, "startIntakeIdentification"],
  resume: [resumeIntakeIdentificationMutation, "resumeIntakeIdentification"],
  correct: [resolveIntakeGroupMutation, "resolveIntakeGroup"],
} as const;

function hasReason(error: unknown, reason: string) {
  return hasGraphQlErrorReason(error, reason, "VALIDATION_ERROR");
}

function isBlocked(error: unknown) {
  return (
    hasReason(error, "INTAKE_PLAN_ROUTE") ||
    hasReason(error, "INTAKE_BATCH_NOT_FOUND")
  );
}

function useIntakePlan(batchId: string) {
  const client = useClient();
  const [reads] = React.useState(createIntakeRequestGuard);
  const pending = React.useRef<Promise<boolean> | null>(null);
  const watching = React.useRef(false);
  const [plan, setPlan] = React.useState<IntakePlan | null>();
  const [refreshing, setRefreshing] = React.useState(false);
  const [failure, setFailure] = React.useState<{ error: unknown } | null>(null);

  const read = React.useCallback(() => {
    if (pending.current) return pending.current;
    const current = reads.begin();
    const request = (async () => {
      try {
        const result = await client
          .query<{ intakePlan: IntakePlan | null }>(
            intakePlanQuery,
            { batchId },
            { requestPolicy: "network-only" },
          )
          .toPromise();
        if (result.error || !result.data) throw result.error;
        if (!current()) return false;
        const next = result.data.intakePlan;
        setPlan(next);
        setFailure(null);
        setRefreshing(false);
        watching.current = next?.state === "RESOLVING";
        return watching.current;
      } catch (error) {
        if (!current()) return false;
        setFailure({ error });
        return watching.current && !isBlocked(error);
      }
    })();
    pending.current = request;
    void request.then(() => {
      if (current()) pending.current = null;
    });
    return request;
  }, [batchId, client, reads]);

  const invalidate = React.useCallback(() => {
    reads.invalidate();
    pending.current = null;
  }, [reads]);

  const poller = useBackoffPoller(pollDelays, read);
  React.useEffect(() => {
    poller.restart();
    return () => {
      invalidate();
      watching.current = false;
    };
  }, [batchId, client, invalidate, poller]);

  return {
    plan,
    refreshing,
    failure,
    retry: poller.restart,
    refresh: () => {
      invalidate();
      watching.current = true;
      setFailure(null);
      setRefreshing(true);
      poller.restart();
    },
  };
}

export function IntakeIdentificationPanel({
  batchId,
  revision,
  sourceFolder,
  sourceFolderPath,
  drive,
  writeEnabled,
  onApproved,
  roots,
}: {
  batchId: string;
  revision: number;
  sourceFolder: string;
  sourceFolderPath: string | null;
  drive: DriveRoot;
  writeEnabled: boolean;
  onApproved: (run: ExecutionRun) => void;
  roots: DriveRoot[];
}) {
  const t = useTranslate();
  const client = useClient();
  const { plan, refreshing, failure, retry, refresh } = useIntakePlan(batchId);
  const [actions] = React.useState(createIntakeRequestGuard);
  const [busy, setBusy] = React.useState(false);
  const [actionError, setActionError] = React.useState<{
    error: unknown;
  } | null>(null);
  const [rebuilding, setRebuilding] = React.useState(false);
  const [correction, setCorrection] = React.useState<{
    group: IntakeGroup;
    pages: number;
  } | null>(null);
  const [restore, setRestore] = React.useState<GroupRestore>();
  const [groupConflict, setGroupConflict] = React.useState(false);
  const heading = React.useRef<HTMLHeadingElement>(null);
  const modalReturn = React.useRef<HTMLElement | null>(null);

  React.useEffect(() => () => actions.invalidate(), [actions]);

  function errorMessage(error: unknown) {
    const message = userFacingGraphQlErrorMessage(
      error,
      t("drive.actionFailed"),
      t,
    );
    return hasReason(error, "INTAKE_PLAN_ROUTE")
      ? `${message} ${t("intake.plan.restoreAccess")}`
      : message;
  }

  async function mutate(
    command: keyof typeof commands,
    variables: Record<string, unknown>,
  ) {
    const current = actions.begin();
    const [mutation, field] = commands[command];
    setBusy(true);
    setActionError(null);
    setGroupConflict(false);
    const outcome = await settleDriveAction(
      () =>
        client
          .mutation<Record<string, boolean>>(mutation, variables)
          .toPromise(),
      field,
    );
    if (!current()) return;
    setBusy(false);
    const correctionRefresh =
      command === "correct" && correction
        ? intakeCorrectionRefresh(
            { id: correction.group.id, pages: correction.pages },
            outcome,
          )
        : null;
    if (outcome.ok || correctionRefresh) {
      setGroupConflict(correctionRefresh?.conflict ?? false);
      setRestore(correctionRefresh?.restore);
      setCorrection(null);
      setRebuilding(false);
      modalReturn.current = heading.current;
      if (outcome.ok) heading.current?.focus();
      refresh();
      return;
    }
    setActionError({ error: outcome.error });
    if (
      correction &&
      (hasReason(outcome.error, "INTAKE_PLAN_STATE") ||
        hasReason(outcome.error, "INTAKE_GROUP_NOT_FOUND"))
    ) {
      setCorrection(null);
      modalReturn.current = heading.current;
      refresh();
      return;
    }
    if (
      hasReason(outcome.error, "INTAKE_PLAN_VERSION") ||
      hasReason(outcome.error, "INTAKE_PLAN_STATE") ||
      hasReason(outcome.error, "INTAKE_GROUP_NOT_FOUND")
    ) {
      retry();
    }
  }

  function start(routes: IntakeRoute[]) {
    return mutate("start", {
      input: {
        batchId,
        expectedRevision: revision,
        expectedPlanVersion: plan?.version,
        routes,
      },
    });
  }

  const resolving = refreshing || plan?.state === "RESOLVING";
  const blocked = isBlocked(failure?.error);
  const progress = blocked
    ? ""
    : resolving
      ? t("intake.plan.resolving")
      : plan?.state === "READY"
        ? t("label.ready")
        : !failure && plan === undefined
          ? t("label.loading")
          : "";
  const failureReason = plan?.reason ?? "INTAKE_PLAN_FAILED";
  const failureKey =
    intakeReasonKey(failureReason) ??
    DRIVE_REFUSAL_KEYS[failureReason] ??
    (Object.hasOwn(ERROR_REASON_KEYS, failureReason)
      ? ERROR_REASON_KEYS[failureReason]
      : undefined);
  const displayedActionError = actionError
    ? errorMessage(actionError.error)
    : null;

  return (
    <section
      aria-labelledby={`intake-identification-${batchId}`}
      className="min-w-0 space-y-3 border-t pt-3"
    >
      <h4
        ref={heading}
        data-plan-heading
        tabIndex={-1}
        id={`intake-identification-${batchId}`}
        className="font-semibold"
      >
        {t("intake.plan.identify")}
      </h4>
      <div
        role="status"
        aria-live="polite"
        aria-atomic="true"
        className={progress ? "text-muted-foreground" : "sr-only"}
      >
        {progress}
      </div>
      {groupConflict ? (
        <p role="alert">{t("intake.refusal.groupVersion")}</p>
      ) : null}
      {failure ? (
        <div className="space-y-2">
          <p role="alert" className="text-[var(--scry-danger-text)]">
            {errorMessage(failure.error)}
          </p>
          <Button type="button" variant="outline" size="sm" onClick={retry}>
            {t("label.retry")}
          </Button>
        </div>
      ) : null}
      {displayedActionError && !rebuilding && !correction ? (
        <p role="alert" className="text-[var(--scry-danger-text)]">
          {displayedActionError}
        </p>
      ) : null}
      {plan === null && !resolving && !failure ? (
        <IntakePlanDestinations
          drives={roots}
          busy={busy}
          onSubmit={(routes) => void start(routes)}
        />
      ) : null}
      {plan?.state === "FAILED" && !resolving && !blocked ? (
        <div className="space-y-2">
          <p role="alert" className="text-[var(--scry-danger-text)]">
            {failureKey ? t(failureKey) : failureReason}
            {failureReason === "INTAKE_PLAN_ROUTE"
              ? ` ${t("intake.plan.restoreAccess")}`
              : null}
          </p>
          <Button
            type="button"
            variant="secondary"
            disabled={busy}
            onClick={() =>
              void mutate("resume", {
                batchId,
                expectedPlanVersion: plan.version,
              })
            }
          >
            {t("activity.jobs.resume")}
          </Button>
        </div>
      ) : null}
      {plan && !resolving && !blocked ? (
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={busy}
          onClick={(event) => {
            modalReturn.current = event.currentTarget;
            setActionError(null);
            setRebuilding(true);
          }}
        >
          {t("intake.plan.rebuild")}
        </Button>
      ) : null}
      {plan?.state === "READY" && !resolving && !blocked ? (
        <IntakePlanResults
          key={plan.version}
          batchId={batchId}
          sourceFolder={sourceFolder}
          roots={roots}
          restore={restore}
          onRefresh={() => {
            heading.current?.focus();
            refresh();
          }}
          onCorrect={(group, pages, trigger) => {
            modalReturn.current = trigger;
            setActionError(null);
            setCorrection({ group, pages });
          }}
        />
      ) : null}
      {plan?.state === "READY" && !resolving && !blocked ? (
        <IntakeExecutionReview
          key={`${revision}:${plan.version}`}
          batchId={batchId}
          revision={revision}
          planVersion={plan.version}
          sourceFolder={sourceFolder}
          sourceFolderPath={sourceFolderPath}
          drive={drive}
          writeEnabled={writeEnabled}
          onApproved={onApproved}
          roots={roots}
          onPlanRefresh={() => {
            heading.current?.focus();
            refresh();
          }}
        />
      ) : null}
      {rebuilding && plan && !blocked ? (
        <IntakePlanDestinations
          drives={roots}
          savedRoutes={plan.routes}
          busy={busy}
          error={displayedActionError}
          onSubmit={(routes) => void start(routes)}
          onClose={() => setRebuilding(false)}
          onCloseFocus={() => modalReturn.current?.focus()}
        />
      ) : null}
      {correction && plan && !blocked ? (
        <IntakeGroupCorrectionDialog
          label={correction.group.label}
          currentTitleId={correction.group.titleId}
          routes={plan.routes}
          busy={busy}
          error={displayedActionError}
          onClose={() => setCorrection(null)}
          onCloseFocus={() => modalReturn.current?.focus()}
          onSubmit={(fields: IntakeGroupCorrection) =>
            void mutate("correct", {
              input: {
                batchId,
                groupId: correction.group.id,
                expectedVersion: correction.group.version,
                ...fields,
              },
            })
          }
        />
      ) : null}
    </section>
  );
}
