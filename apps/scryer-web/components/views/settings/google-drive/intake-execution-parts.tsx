import * as React from "react";
import { CombinedError, useClient, useQuery } from "urql";

import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import { hasGraphQlErrorReason } from "@/lib/graphql/error-message";
import { settleDriveAction } from "@/lib/utils/drive";
import { executionErrorMessage } from "@/lib/utils/intake-execution-review";
import {
  createExecutionAttempts,
  type ExecutionRun,
} from "@/lib/utils/intake-execution-run";
import type { IntakePage } from "@/lib/utils/intake-identification";
import { intakeReasonKey } from "@/lib/utils/intake-refusal-keys";

export const intakeActionClass = "h-auto min-h-8 max-w-full whitespace-normal";
export const intakeDialogClass =
  "[&>div:last-child]:flex-wrap [&_button]:h-auto [&_button]:whitespace-normal";

export const intakeNetwork = { requestPolicy: "network-only" } as const;

export function formatIntakeCount(count: number) {
  return count.toLocaleString(
    typeof document === "undefined"
      ? undefined
      : document.documentElement.lang || undefined,
  );
}

export function isExecutionVersionChanged(error: unknown) {
  return [
    "INTAKE_EXEC_VERSION_CHANGED",
    "INTAKE_EXEC_SELECTION_STALE",
    "INTAKE_EXEC_REVIEW_STALE",
    "INTAKE_PLAN_VERSION",
    "INTAKE_BATCH_REVISION",
  ].some((reason) => hasGraphQlErrorReason(error, reason, "VALIDATION_ERROR"));
}

export function useIntakeRunMutation() {
  const client = useClient();
  const lock = React.useRef(false);
  const mounted = React.useRef(false);
  const [busy, setBusy] = React.useState(false);
  const [attempts] = React.useState(() =>
    createExecutionAttempts(() =>
      Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) =>
        byte.toString(16).padStart(2, "0"),
      ).join(""),
    ),
  );
  React.useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  async function send(
    document: string,
    variables: Record<string, unknown>,
    receive: (
      result: Awaited<ReturnType<typeof settleDriveAction<ExecutionRun>>>,
    ) => void | Promise<void>,
    requestScope?: readonly (string | number | null)[],
  ) {
    if (lock.current) return;
    lock.current = true;
    setBusy(true);
    try {
      const result = await settleDriveAction<ExecutionRun>(
        () =>
          client
            .mutation(
              document,
              requestScope
                ? { ...variables, requestId: attempts.idFor(requestScope) }
                : variables,
            )
            .toPromise(),
        "run",
      );
      if (
        requestScope &&
        (result.ok ||
          (result.error instanceof CombinedError && !result.error.networkError))
      ) {
        attempts.clear(requestScope);
      }
      if (mounted.current) await receive(result);
    } finally {
      lock.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  return { busy, lock, send };
}

export function useIntakeExecutionPage<
  T,
  P extends IntakePage<T> = IntakePage<T>,
>(query: string, variables: Record<string, string | null>, pause = false) {
  const [cursors, setCursors] = React.useState<(string | null)[]>([null]);
  const after = cursors.at(-1) ?? null;
  const [result, reread] = useQuery<{ page: P }>({
    query,
    variables: { ...variables, after },
    pause,
    ...intakeNetwork,
  });
  const current = result.operation?.variables?.after === after;
  const pending = !pause && (!current || result.fetching);
  // urql retains the last result while the same page is fetching.
  const page = current ? result.data?.page : undefined;
  return {
    page,
    pending,
    error: current ? result.error : undefined,
    reload: reread,
    number: cursors.length,
    first: () => {
      if (after === null) reread(intakeNetwork);
      else setCursors([null]);
    },
    previous: () =>
      setCursors((stack) => (stack.length > 1 ? stack.slice(0, -1) : stack)),
    next: () => {
      if (page?.nextCursor) setCursors([...cursors, page.nextCursor]);
    },
  };
}

export function IntakeExecutionPager({
  listing,
  disabled = false,
}: {
  listing: Pick<
    ReturnType<typeof useIntakeExecutionPage<unknown>>,
    "number" | "page" | "previous" | "next"
  >;
  disabled?: boolean;
}) {
  const t = useTranslate();
  if (listing.number === 1 && !listing.page?.nextCursor) return null;
  return (
    <div className="flex flex-wrap items-center gap-2">
      <span className="text-muted-foreground">
        {t("catalogSources.pageNumber", { page: listing.number })}
      </span>
      <Button
        type="button"
        variant="secondary"
        size="sm"
        onClick={listing.previous}
        disabled={disabled || listing.number === 1}
      >
        {t("pendingImports.prev")}
      </Button>
      <Button
        type="button"
        variant="secondary"
        size="sm"
        onClick={listing.next}
        disabled={disabled || !listing.page?.nextCursor}
      >
        {t("pendingImports.next")}
      </Button>
    </div>
  );
}

export function IntakeExecutionError({
  error,
  retry,
  mutation = false,
}: {
  error: unknown;
  retry?: () => void;
  mutation?: boolean;
}) {
  const t = useTranslate();
  return (
    <div className="space-y-2">
      <p role="alert" className="wrap-anywhere text-[var(--scry-danger-text)]">
        {executionErrorMessage(
          error,
          t,
          mutation ? "drive.actionFailed" : undefined,
        )}
      </p>
      {retry ? (
        <Button type="button" variant="outline" size="sm" onClick={retry}>
          {t("label.retry")}
        </Button>
      ) : null}
    </div>
  );
}

export function IntakeExecutionReason({
  code,
  fallback,
}: {
  code: string | null;
  fallback?: string;
}) {
  const t = useTranslate();
  const key = (code && intakeReasonKey(code)) || fallback;
  return key || code ? (
    <p className="wrap-anywhere text-muted-foreground">{key ? t(key) : code}</p>
  ) : null;
}

export function IntakeExecutionLocations({
  locations,
}: {
  locations: {
    before: string | null;
    beforeMissing?: boolean;
    after: string | null;
    proven: boolean;
  };
}) {
  const t = useTranslate();
  return (
    <ul className="space-y-1 wrap-anywhere">
      <li>
        {t("episodeMerge.before", {
          value:
            locations.before ??
            t(locations.beforeMissing ? "label.none" : "label.unknown"),
        })}
      </li>
      <li>
        {t(
          locations.proven
            ? "episodeMerge.after"
            : "intake.archive.plannedAfter",
          {
            value: locations.after ?? t("label.unknown"),
          },
        )}
      </li>
    </ul>
  );
}
