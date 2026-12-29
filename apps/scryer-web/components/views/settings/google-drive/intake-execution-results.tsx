import * as React from "react";
import { useClient, useQuery } from "urql";

import { DecisionTag } from "@/components/common/decision-tag";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { useTranslate } from "@/lib/context/translate-context";
import {
  intakeExecutionCountsQuery,
  intakeExecutionGroupsQuery,
  intakeExecutionItemsQuery,
  setIntakeExecutionSelectionMutation,
} from "@/lib/graphql/intake";
import { settleDriveAction, type DriveRoot } from "@/lib/utils/drive";
import {
  applyExecutionSelection,
  executionErrorMessage,
  executionErrorState,
  executionItemReason,
  executionReviewState,
  executionSelectionVariables,
  executionSurvivorLocation,
  type ExecutionAction,
  type ExecutionGroup,
  type ExecutionItem,
  type ExecutionPreview,
  type ExecutionSelection,
} from "@/lib/utils/intake-execution-review";
import {
  createIntakeRequestGuard,
  type IntakePage,
} from "@/lib/utils/intake-identification";

import { CatalogComparisonPager } from "../catalog-sources/catalog-comparison-parts";
import { FileLocationText } from "./intake-plan-results";

const actions = {
  ARCHIVE_IDENTICAL: {
    key: "intake.execution.archive",
    symbol: "folder",
    tone: "info",
  },
  PUBLISH: {
    key: "intake.execution.publish",
    symbol: "move",
    tone: "info",
  },
  KEEP: { key: "intake.execution.keep", symbol: "dash", tone: "neutral" },
} as const;
type Count = { action: ExecutionAction; count: number };
type OnUnavailable = (error: unknown) => void;
type Alert = { value: unknown };
const network = { requestPolicy: "network-only" } as const;

function useReviewPage<T>(
  query: string,
  scope: ReviewScope,
  groupId?: string,
  pause = false,
) {
  const [cursors, setCursors] = React.useState<(string | null)[]>([null]);
  const [paged, setPaged] = React.useState(false);
  const after = cursors.at(-1) ?? null;
  const [result, retry] = useQuery<{ page: IntakePage<T> }>({
    query,
    pause,
    variables: { previewId: scope.previewId, groupId, after },
    ...network,
  });
  const current = result.operation?.variables?.after === after;
  const error = current ? result.error : undefined;
  React.useEffect(() => {
    if (error) scope.onUnavailable(error);
  }, [error, scope]);
  const page = current && !error ? result.data?.page : undefined;
  return {
    page,
    error,
    loading: !current || result.fetching,
    number: cursors.length,
    paged: paged || Boolean(page?.nextCursor),
    reload: () => retry(network),
    previous: () => {
      scope.onPageChange();
      setCursors(cursors.slice(0, -1));
    },
    next: () => {
      if (page?.nextCursor) {
        scope.onPageChange();
        setPaged(true);
        setCursors([...cursors, page.nextCursor]);
      }
    },
  };
}

function ReviewPages<T>({
  listing,
  busy,
}: {
  listing: ReturnType<typeof useReviewPage<T>>;
  busy?: boolean;
}) {
  const t = useTranslate();
  const id = React.useId();
  return (
    <>
      {listing.loading ? (
        <p role="status" className="text-sm">
          {t("label.loading")}
        </p>
      ) : null}
      {listing.error ? (
        <ReviewError error={listing.error} retry={listing.reload} />
      ) : null}
      {listing.paged ? (
        <CatalogComparisonPager
          idPrefix={id}
          pageNumber={listing.number}
          hasNext={Boolean(listing.page?.nextCursor)}
          loading={Boolean(busy || listing.loading)}
          onPrevious={listing.previous}
          onNext={listing.next}
        />
      ) : null}
    </>
  );
}

function PageButton({
  unavailable,
  onClick,
  children,
}: {
  unavailable?: boolean;
  onClick: () => void;
  children: React.ReactNode;
}) {
  return (
    <Button
      type="button"
      variant="outline"
      size="sm"
      aria-disabled={unavailable}
      className="h-auto min-h-8 max-w-full whitespace-normal aria-disabled:opacity-50"
      onClick={() => {
        if (!unavailable) onClick();
      }}
    >
      {children}
    </Button>
  );
}

function ReviewError({
  error,
  retry,
  fallbackKey,
}: {
  error: unknown;
  retry?: () => void;
  fallbackKey?: string;
}) {
  const t = useTranslate();
  return (
    <div className="space-y-2">
      <p
        role="alert"
        className="wrap-anywhere text-sm text-[var(--scry-danger-text)]"
      >
        {executionErrorMessage(error, t, fallbackKey)}
      </p>
      {retry ? (
        <PageButton onClick={retry}>{t("label.retry")}</PageButton>
      ) : null}
    </div>
  );
}

function ActionTag({ action }: { action: ExecutionAction }) {
  const t = useTranslate();
  const { key, ...appearance } = actions[action];
  return <DecisionTag label={t(key)} {...appearance} />;
}

function fileLocation(path: string, root?: string) {
  const slash = path.lastIndexOf("/");
  const parent = slash === 0 ? "/" : path.slice(0, Math.max(0, slash));
  const folder = [root, parent].filter(Boolean).join("/");
  return { name: path.slice(slash + 1), folder };
}

type Locations = {
  sourceFolder: string;
  sourceDrive?: string;
  rootsById: ReadonlyMap<string, DriveRoot>;
};

type ReviewScope = Locations & {
  previewId: string;
  onUnavailable: OnUnavailable;
  onPageChange: () => void;
};

function ReviewFile({
  item,
  sourceFolder,
  sourceDrive,
  rootsById,
}: Locations & { item: ExecutionItem }) {
  const t = useTranslate();
  const { key, blocked } = executionItemReason(item.action, item.reason);
  const root =
    item.proposedDestination &&
    rootsById.get(item.proposedDestination.driveFolderId);
  const libraryFolder = root
    ? `${root.driveName}/${root.folderName}`
    : undefined;
  const paths: { label: string; path: string | null; root?: string }[] = [
    {
      label: "intake.execution.sourcePath",
      path: item.sourcePath,
      root: sourceFolder,
    },
  ];
  if (item.action !== "KEEP") {
    paths.push({
      label: "rename.proposedPath",
      path: item.destinationPath,
      root: item.action === "ARCHIVE_IDENTICAL" ? sourceDrive : libraryFolder,
    });
    const survivor = executionSurvivorLocation(item, sourceDrive);
    if (survivor) paths.push(survivor);
  }
  const newFolders = blocked
    ? []
    : item.folders.flatMap((segment, index, folders) =>
        segment.id === null
          ? [
              folders
                .slice(0, index + 1)
                .map((folder) => folder.name)
                .join("/"),
            ]
          : [],
      );
  return (
    <li className="min-w-0 space-y-2 rounded-md border p-3">
      <div className="flex flex-wrap gap-2">
        <ActionTag action={item.action} />
        {blocked ? (
          <DecisionTag
            label={t("rename.tag.blocked")}
            symbol="block"
            tone="negative"
          />
        ) : null}
      </div>
      {item.reason ? (
        <p className="wrap-anywhere text-sm">{key ? t(key) : item.reason}</p>
      ) : null}
      <dl className="grid min-w-0 gap-2 sm:grid-cols-2">
        {paths.map(({ label, path, root }) => (
          <div key={label} className="min-w-0">
            <dt className="text-xs text-muted-foreground">{t(label)}</dt>
            <dd>
              {path ? (
                <FileLocationText location={fileLocation(path, root)} />
              ) : (
                t("intake.plan.noDestination")
              )}
            </dd>
          </div>
        ))}
      </dl>
      {newFolders.length ? (
        <ul className="space-y-1">
          {newFolders.map((path) => (
            <li
              key={path}
              className="flex flex-wrap items-center gap-2 text-sm"
            >
              <DecisionTag
                label={t("intake.execution.createFolder")}
                symbol="folder"
                tone="info"
              />
              <span dir="auto" className="min-w-0 wrap-anywhere">
                {path}
              </span>
            </li>
          ))}
        </ul>
      ) : null}
    </li>
  );
}

function ReviewGroup({
  group,
  scope,
  busy,
  onSelect,
}: {
  group: ExecutionGroup;
  scope: ReviewScope;
  busy: boolean;
  onSelect: (selection: ExecutionSelection) => void;
}) {
  const t = useTranslate();
  const [visited, setVisited] = React.useState(false);
  const items = useReviewPage<ExecutionItem>(
    intakeExecutionItemsQuery,
    scope,
    group.id,
    !visited,
  );
  return (
    <li className="relative min-w-0 rounded-md border">
      <Checkbox
        className="absolute start-2 top-2 size-6"
        aria-label={t("intake.execution.selectGroup", { group: group.label })}
        checked={group.selected}
        disabled={!group.eligible}
        aria-disabled={busy || !group.eligible}
        onCheckedChange={(checked) => {
          if (!busy)
            onSelect({ groupId: group.id, selected: checked === true });
        }}
      />
      <details
        className="min-w-0"
        onToggle={(event) => {
          if (event.currentTarget.open) setVisited(true);
        }}
      >
        <summary className="cursor-pointer rounded-md p-3 ps-10 wrap-anywhere focus-visible:ring-2 focus-visible:ring-ring">
          <span dir="auto" className="me-2 font-medium">
            {group.label}
          </span>
          {!group.eligible ? (
            <DecisionTag
              label={t("intake.execution.unselectable")}
              symbol="dash"
              tone="neutral"
            />
          ) : null}
        </summary>
        {visited ? (
          <div
            className="min-w-0 space-y-2 border-t p-2"
            aria-busy={items.loading}
          >
            {items.page?.items.length === 0 ? <p>{t("label.none")}</p> : null}
            <ul className="space-y-2">
              {items.page?.items.map((item) => (
                <ReviewFile key={item.id} item={item} {...scope} />
              ))}
            </ul>
            <ReviewPages listing={items} />
          </div>
        ) : null}
      </details>
    </li>
  );
}

export function IntakeExecutionResults({
  ref,
  preview,
  readPreview,
  onPreview,
  onUnavailable,
  onPageChange,
  roots,
  sourceFolder,
  sourceDrive,
}: {
  ref: React.Ref<HTMLDivElement>;
  preview: ExecutionPreview;
  readPreview: (id: string) => Promise<ExecutionPreview>;
  onPreview: (next: ExecutionPreview) => void;
  onUnavailable: OnUnavailable;
  onPageChange: () => void;
  roots: DriveRoot[];
  sourceFolder: string;
  sourceDrive?: string;
}) {
  const t = useTranslate();
  const client = useClient();
  const [guard] = React.useState(createIntakeRequestGuard);
  React.useEffect(() => () => guard.invalidate(), [guard]);
  const [busy, setBusy] = React.useState(false);
  const [syncState, setSyncState] = React.useState<"needed" | "done" | null>(
    null,
  );
  const [selectionError, setSelectionError] = React.useState<Alert | null>(
    null,
  );
  const needsSync = syncState === "needed";
  const scope = React.useMemo(
    () => ({
      previewId: preview.id,
      sourceFolder,
      sourceDrive,
      onUnavailable,
      onPageChange,
      rootsById: new Map(roots.map((root) => [root.folderId, root])),
    }),
    [onPageChange, onUnavailable, preview.id, roots, sourceDrive, sourceFolder],
  );
  const groups = useReviewPage<ExecutionGroup>(
    intakeExecutionGroupsQuery,
    scope,
  );
  const [confirmed, setConfirmed] = React.useState<{
    page: IntakePage<ExecutionGroup>;
    rows: ExecutionGroup[];
  }>();
  const rows =
    confirmed && confirmed.page === groups.page
      ? confirmed.rows
      : groups.page?.items;
  const [totals, retryTotals] = useQuery<{ counts: Count[] }>({
    query: intakeExecutionCountsQuery,
    variables: { previewId: preview.id },
    ...network,
  });
  React.useEffect(() => {
    if (totals.error) onUnavailable(totals.error);
  }, [onUnavailable, totals.error]);
  const counts = new Map(
    totals.data?.counts.map(({ action, count }) => [action, count]),
  );
  const state = executionReviewState(
    preview,
    0,
    groups.page?.items.length === 0,
  );

  async function sync() {
    const current = guard.begin();
    setBusy(true);
    setSelectionError(null);
    try {
      const next = await readPreview(preview.id);
      if (!current()) return;
      onPreview(next);
      if (next.state === "READY") {
        groups.reload();
        setSyncState("done");
      }
    } catch (cause) {
      if (current()) {
        setSelectionError({ value: cause });
        onUnavailable(cause);
      }
    } finally {
      if (current()) setBusy(false);
    }
  }

  async function select(selection: ExecutionSelection) {
    if (busy || needsSync || groups.loading || !groups.page || !rows) return;
    const current = guard.begin();
    setBusy(true);
    setSyncState(null);
    setSelectionError(null);
    const result = await settleDriveAction(
      () =>
        client
          .mutation<{ preview: ExecutionPreview }>(
            setIntakeExecutionSelectionMutation,
            executionSelectionVariables(preview, selection),
          )
          .toPromise(),
      "preview",
    );
    if (!current()) return;
    if (result.ok) {
      onPreview(result.value);
      setConfirmed({
        page: groups.page,
        rows: applyExecutionSelection(rows, selection),
      });
    } else if (executionErrorState(result.error) === "conflict") {
      setSyncState("needed");
      await sync();
      return;
    } else {
      onUnavailable(result.error);
      setSelectionError({ value: result.error });
    }
    setBusy(false);
  }

  const disabled = busy || needsSync || groups.loading || !groups.page;
  const notice = {
    needed: "intake.refusal.execSelectionStale",
    done: "intake.execution.selectionReloaded",
  };
  const syncing =
    needsSync || (syncState === "done" && (groups.loading || groups.error));
  const message = syncing
    ? notice.needed
    : busy
      ? "label.saving"
      : syncState && notice.done;

  return (
    <div ref={ref} className="min-w-0 space-y-3">
      {totals.error ? (
        <ReviewError error={totals.error} retry={() => retryTotals(network)} />
      ) : totals.data ? (
        <div className="space-y-1">
          <dl className="grid gap-2 sm:grid-cols-3">
            {(Object.keys(actions) as ExecutionAction[]).map((action) => (
              <div key={action} className="min-w-0 rounded-md border p-2">
                <dt>
                  <ActionTag action={action} />
                </dt>
                <dd className="mt-1 text-lg font-semibold tabular-nums">
                  {(counts.get(action) ?? 0).toLocaleString()}
                </dd>
              </div>
            ))}
          </dl>
          <p className="text-sm text-muted-foreground">
            {t("intake.execution.countsIncludeBlocked")}
          </p>
        </div>
      ) : (
        <p className="text-sm text-muted-foreground">{t("label.loading")}</p>
      )}
      <h6 className="font-medium">{t("intake.plan.groups")}</h6>
      {state === "empty" ? (
        <p role="status">{t("intake.execution.empty")}</p>
      ) : (
        <div className="flex flex-wrap gap-2">
          {[true, false].map((selected) => (
            <PageButton
              key={String(selected)}
              unavailable={disabled}
              onClick={() => void select({ selected })}
            >
              {t(
                selected
                  ? "intake.execution.selectEligible"
                  : "intake.execution.clearSelection",
              )}
            </PageButton>
          ))}
        </div>
      )}
      <p role="status" className={message ? "text-sm" : "sr-only"}>
        {message ? t(message) : ""}
      </p>
      {selectionError ? (
        <ReviewError
          error={selectionError.value}
          retry={needsSync && !busy ? sync : undefined}
          fallbackKey={needsSync ? undefined : "error.fallback.failedToSave"}
        />
      ) : null}
      <ul className="space-y-2" aria-busy={groups.loading || busy}>
        {rows?.map((group) => (
          <ReviewGroup
            key={group.id}
            group={group}
            scope={scope}
            busy={disabled}
            onSelect={select}
          />
        ))}
      </ul>
      <ReviewPages listing={groups} busy={busy || needsSync} />
    </div>
  );
}
