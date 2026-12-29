import * as React from "react";
import { useClient, useQuery } from "urql";

import { DecisionCodeTag, DecisionTag } from "@/components/common/decision-tag";
import { Button } from "@/components/ui/button";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { useTranslate } from "@/lib/context/translate-context";
import {
  hasGraphQlErrorReason,
  userFacingGraphQlErrorMessage,
} from "@/lib/graphql/error-message";
import {
  intakePlanCountsQuery,
  intakePlanGroupsQuery,
  intakePlanItemsQuery,
} from "@/lib/graphql/intake";
import type { DriveRoot } from "@/lib/utils/drive";
import { mergeIntakePage } from "@/lib/utils/intake-draft";
import {
  compareIntakeFile,
  createIntakeRequestGuard,
  type GroupRestore,
  intakeGroupLinkKey,
  type IntakeGroup,
  type IntakePage,
  type IntakePlanFile,
  readIntakePages,
} from "@/lib/utils/intake-identification";
import { intakeReasonKey } from "@/lib/utils/intake-refusal-keys";

function usePlanPages<T extends { id: string }>(
  query: string,
  batchId: string,
  groupId?: string,
  restore?: GroupRestore,
) {
  const client = useClient();
  const [guard] = React.useState(createIntakeRequestGuard);
  const [page, setPage] = React.useState<IntakePage<T> | null>(null);
  const [pages, setPages] = React.useState(0);
  const [loading, setLoading] = React.useState(true);
  const [failure, setFailure] = React.useState<{
    error: unknown;
    after: string | null;
  } | null>(null);

  const load = React.useCallback(
    async (after: string | null = null) => {
      const current = guard.begin();
      setLoading(true);
      setFailure(null);
      try {
        const next = await readIntakePages(
          async (cursor) => {
            const variables = groupId
              ? { batchId, groupId, after: cursor }
              : { batchId, after: cursor };
            const result = await client
              .query<{ page: IntakePage<T> }>(query, variables, {
                requestPolicy: "network-only",
              })
              .toPromise();
            if (result.error || !result.data) throw result.error;
            return result.data.page;
          },
          after,
          after === null ? (restore?.pages ?? 1) : 1,
          current,
        );
        if (!next || !current()) return;
        const { pages: reads, ...nextPage } = next;
        setPage((previous) =>
          mergeIntakePage(after ? previous : null, nextPage),
        );
        setPages((previous) => (after ? previous + reads : reads));
      } catch (error) {
        if (current()) setFailure({ error, after });
      } finally {
        if (current()) setLoading(false);
      }
    },
    [batchId, client, groupId, guard, query, restore],
  );

  React.useEffect(() => {
    void load();
    return () => guard.invalidate();
  }, [guard, load]);

  return { page, pages, loading, failure, load };
}

function planChanged(error: unknown) {
  return [
    "INTAKE_PLAN_STATE",
    "INTAKE_CURSOR_INVALID",
    "INTAKE_PLAN_ROUTE",
  ].some((reason) => hasGraphQlErrorReason(error, reason, "VALIDATION_ERROR"));
}

function PageActions({
  loading,
  failure,
  cursor,
  load,
  onRefresh,
}: {
  loading: boolean;
  failure: { error: unknown; after: string | null } | null;
  cursor: string | null | undefined;
  load: (after?: string | null) => Promise<void>;
  onRefresh: () => void;
}) {
  const t = useTranslate();
  const stale = failure && planChanged(failure.error);
  return (
    <>
      {loading ? <p role="status">{t("label.loading")}</p> : null}
      {failure ? (
        <div className="space-y-2">
          <p role="alert" className="text-[var(--scry-danger-text)]">
            {userFacingGraphQlErrorMessage(
              failure.error,
              t("status.failedToLoad"),
              t,
            )}
          </p>
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={stale ? onRefresh : () => void load(failure.after)}
          >
            {t(stale ? "label.refresh" : "label.retry")}
          </Button>
        </div>
      ) : cursor ? (
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={loading}
          onClick={() => void load(cursor)}
        >
          {t("label.loadMore")}
        </Button>
      ) : null}
    </>
  );
}

export function FileLocationText({
  location,
}: {
  location: { name: string; folder: string };
}) {
  return (
    <>
      <div dir="auto" className="wrap-anywhere font-medium">
        {location.name}
      </div>
      {location.folder ? (
        <div dir="auto" className="wrap-anywhere text-xs text-muted-foreground">
          {location.folder}
        </div>
      ) : null}
    </>
  );
}

function FileLocation({
  label,
  location,
}: {
  label: string;
  location: { name: string; folder: string } | null;
}) {
  const t = useTranslate();
  return (
    <TableCell role="cell" className="block align-top sm:table-cell">
      <div className="text-xs font-medium text-muted-foreground sm:hidden">
        {label}
      </div>
      {location ? (
        <FileLocationText location={location} />
      ) : (
        <>
          <span aria-hidden="true">—</span>
          <span className="sr-only">{t("intake.plan.noDestination")}</span>
        </>
      )}
    </TableCell>
  );
}

export function IntakePlanFileRow({
  file,
  sourceFolder,
  destinationRoot,
}: {
  file: IntakePlanFile;
  sourceFolder: string;
  destinationRoot?: string;
}) {
  const t = useTranslate();
  const { before, after, compared } = compareIntakeFile(
    file,
    sourceFolder,
    destinationRoot,
  );
  const reason = intakeReasonKey(file.reason);
  return (
    <TableRow role="row" className="block sm:table-row">
      <FileLocation label={t("rename.currentPath")} location={before} />
      <FileLocation label={t("rename.proposedPath")} location={after} />
      <TableCell role="cell" className="block align-top sm:table-cell">
        <DecisionCodeTag code={file.decision} />
        <div className="mt-1 wrap-anywhere text-xs text-muted-foreground">
          {reason ? t(reason) : file.reason}
        </div>
        {compared ? (
          <div className="mt-2">
            <div className="text-xs text-muted-foreground">
              {t("intake.plan.comparedWith")}
            </div>
            <FileLocationText location={compared} />
          </div>
        ) : null}
      </TableCell>
    </TableRow>
  );
}

function GroupFiles({
  batchId,
  groupId,
  sourceFolder,
  drives,
  onRefresh,
}: {
  batchId: string;
  groupId: string;
  sourceFolder: string;
  drives: ReadonlyMap<string, DriveRoot>;
  onRefresh: () => void;
}) {
  const t = useTranslate();
  const { page, loading, failure, load } = usePlanPages<IntakePlanFile>(
    intakePlanItemsQuery,
    batchId,
    groupId,
  );
  return (
    <>
      {page?.items.length === 0 ? <p>{t("label.none")}</p> : null}
      {page?.items.length ? (
        <Table role="table" layout="fixed" className="block sm:table">
          <TableHeader role="rowgroup" className="sr-only sm:not-sr-only">
            <TableRow role="row">
              <TableHead role="columnheader" scope="col">
                {t("rename.currentPath")}
              </TableHead>
              <TableHead role="columnheader" scope="col">
                {t("rename.proposedPath")}
              </TableHead>
              <TableHead role="columnheader" scope="col">
                {t("intake.plan.decision")}
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody role="rowgroup" className="block sm:table-row-group">
            {page.items.map((file) => {
              const folderId = file.destination?.driveFolderId;
              const drive = folderId ? drives.get(folderId) : undefined;
              return (
                <IntakePlanFileRow
                  key={file.id}
                  file={file}
                  sourceFolder={sourceFolder}
                  destinationRoot={
                    drive ? `${drive.driveName}/${drive.folderName}` : undefined
                  }
                />
              );
            })}
          </TableBody>
        </Table>
      ) : null}
      <PageActions
        loading={loading}
        failure={failure}
        cursor={page?.nextCursor}
        load={load}
        onRefresh={onRefresh}
      />
    </>
  );
}

function GroupRow({
  batchId,
  group,
  sourceFolder,
  drives,
  restore,
  onCorrect,
  onRefresh,
}: {
  batchId: string;
  group: IntakeGroup;
  sourceFolder: string;
  drives: ReadonlyMap<string, DriveRoot>;
  restore: boolean;
  onRefresh: () => void;
  onCorrect: (group: IntakeGroup, trigger: HTMLButtonElement) => void;
}) {
  const t = useTranslate();
  const [open, setOpen] = React.useState(restore);
  const [visited, setVisited] = React.useState(restore);
  const summary = React.useRef<HTMLElement>(null);
  React.useEffect(() => {
    if (!restore) return;
    // Someone already working elsewhere on the page keeps their place.
    const active = document.activeElement;
    if (
      !active ||
      active === document.body ||
      active.hasAttribute("data-plan-heading")
    ) {
      summary.current?.focus();
    }
  }, [restore]);
  return (
    <li className="min-w-0 rounded-md border">
      <details
        open={open}
        onToggle={(event) => {
          setOpen(event.currentTarget.open);
          if (event.currentTarget.open) setVisited(true);
        }}
      >
        <summary
          ref={summary}
          className="cursor-pointer wrap-anywhere rounded-md p-3 focus-visible:ring-2 focus-visible:ring-ring"
        >
          <span className="me-2 font-medium" dir="auto">
            {group.label}
          </span>
          <DecisionTag
            label={t(intakeGroupLinkKey(group.titleId))}
            symbol={group.titleId ? "link" : "dash"}
            tone={group.titleId ? "info" : "neutral"}
          />
        </summary>
        <div className="space-y-2 border-t p-2">
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={(event) => onCorrect(group, event.currentTarget)}
          >
            {t("intake.plan.correct")}
          </Button>
          {visited ? (
            <GroupFiles
              batchId={batchId}
              groupId={group.id}
              sourceFolder={sourceFolder}
              drives={drives}
              onRefresh={onRefresh}
            />
          ) : null}
        </div>
      </details>
    </li>
  );
}

function IntakePlanTotals({
  batchId,
  onRefresh,
}: {
  batchId: string;
  onRefresh: () => void;
}) {
  const t = useTranslate();
  const [result, retry] = useQuery<{
    intakePlanCounts: { decision: string; count: number }[];
  }>({
    query: intakePlanCountsQuery,
    variables: { batchId },
    requestPolicy: "network-only",
  });
  if (result.error) {
    const stale = planChanged(result.error);
    return (
      <div className="space-y-2">
        <p role="alert" className="text-[var(--scry-danger-text)]">
          {userFacingGraphQlErrorMessage(
            result.error,
            t("status.failedToLoad"),
            t,
          )}
        </p>
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={
            stale ? onRefresh : () => retry({ requestPolicy: "network-only" })
          }
        >
          {t(stale ? "label.refresh" : "label.retry")}
        </Button>
      </div>
    );
  }
  if (!result.data) return <p role="status">{t("label.loading")}</p>;
  return (
    <ul className="flex flex-wrap gap-2" aria-label={t("intake.plan.decision")}>
      {result.data.intakePlanCounts.map(({ decision, count }) => (
        <li key={decision}>
          <DecisionCodeTag code={decision} count={count} />
        </li>
      ))}
    </ul>
  );
}

export function IntakePlanResults({
  batchId,
  sourceFolder,
  roots,
  restore,
  onCorrect,
  onRefresh,
}: {
  batchId: string;
  sourceFolder: string;
  roots: DriveRoot[];
  restore?: GroupRestore;
  onRefresh: () => void;
  onCorrect: (
    group: IntakeGroup,
    pages: number,
    trigger: HTMLButtonElement,
  ) => void;
}) {
  const t = useTranslate();
  const { page, pages, loading, failure, load } = usePlanPages<IntakeGroup>(
    intakePlanGroupsQuery,
    batchId,
    undefined,
    restore,
  );
  const drives = React.useMemo(
    () => new Map(roots.map((root) => [root.folderId, root])),
    [roots],
  );
  return (
    <div className="min-w-0 space-y-3">
      <IntakePlanTotals batchId={batchId} onRefresh={onRefresh} />
      <h5 className="font-medium">{t("intake.plan.groups")}</h5>
      {page?.items.length === 0 ? <p>{t("label.none")}</p> : null}
      <ul className="space-y-2">
        {page?.items.map((group) => (
          <GroupRow
            key={group.id}
            batchId={batchId}
            group={group}
            sourceFolder={sourceFolder}
            drives={drives}
            onRefresh={onRefresh}
            restore={group.id === restore?.id}
            onCorrect={(group, trigger) => onCorrect(group, pages, trigger)}
          />
        ))}
      </ul>
      <PageActions
        loading={loading}
        failure={failure}
        cursor={page?.nextCursor}
        load={load}
        onRefresh={onRefresh}
      />
    </div>
  );
}
