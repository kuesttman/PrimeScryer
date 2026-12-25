import * as React from "react";
import type { Client } from "urql";

import {
  OperationsCenter,
  type OperationsPart,
} from "@/components/views/dashboard/operations-center";
import { useFacets } from "@/lib/facets/use-facets";
import {
  operationsCatalogComparisonsQuery,
  operationsCatalogSourcesQuery,
  operationsJobsQuery,
  operationsStorageQuery,
} from "@/lib/graphql/operations-center";
import { useAuth } from "@/lib/hooks/use-auth";
import type { DashboardOverview } from "@/lib/types";
import type {
  DashboardPanelKey,
  DashboardPanelStates,
  createDashboardRefresh,
} from "@/lib/utils/dashboard-refresh";
import {
  OPS_CATALOG_SOURCES_LIMIT,
  OPS_FAILED_JOBS_LIMIT,
  buildOpsCoverage,
  buildOpsQueue,
  buildOpsRunning,
  opsAttention,
  type OpsCatalogData,
  type OpsCatalogSource,
  type OpsJobsData,
  type OpsStorageRoot,
} from "@/lib/utils/operations-center";
import { APP_PERMISSIONS, hasAnyAppPermission } from "@/lib/utils/permissions";

type DashboardRefresh = ReturnType<typeof createDashboardRefresh>;

type CatalogSourceRow = Omit<OpsCatalogSource, "comparison">;

const PART_PANEL: Readonly<Record<OperationsPart, DashboardPanelKey>> = {
  attention: "overview",
  jobs: "opsJobs",
  storage: "opsStorage",
  catalog: "opsCatalog",
};

/**
 * The operations block's reads and model. Its queue shares the dashboard's
 * overview read (the badge counts the page already holds) and adds three of
 * its own, each published and retried independently through the dashboard's
 * refresh, so a failed read costs only its part of the block.
 */
export function useDashboardOperations({
  client,
  refresh,
  panels,
  overview,
  refreshOverview,
}: {
  client: Client;
  refresh: DashboardRefresh;
  panels: DashboardPanelStates;
  overview: DashboardOverview | null;
  refreshOverview: (invalidate?: boolean) => Promise<void>;
}) {
  const { user } = useAuth();
  const { ids: visibleFacets, isVisible } = useFacets();
  // Catalog sources answer only to those who manage catalog settings; for
  // anyone else the part is absent rather than a refused read.
  const canReadCatalog = hasAnyAppPermission(user, [
    APP_PERMISSIONS.manageCatalogSettings,
  ]);

  const [jobs, setJobs] = React.useState<OpsJobsData | null>(null);
  const [storage, setStorage] = React.useState<OpsStorageRoot[] | null>(null);
  const [catalog, setCatalog] = React.useState<OpsCatalogData | null>(null);
  // The clock the stalled check reads: moved on by each read of the jobs,
  // never during render.
  const [readAtMs, setReadAtMs] = React.useState(() => Date.now());

  const refreshJobs = React.useCallback(
    (invalidate = false) =>
      refresh.run(
        "opsJobs",
        async () => {
          const { data, error } = await client
            .query(operationsJobsQuery, { failedLimit: OPS_FAILED_JOBS_LIMIT })
            .toPromise();
          if (error) throw error;
          return () => {
            setJobs({
              services: data?.services ?? [],
              activeJobRuns: data?.activeJobRuns ?? [],
              failedJobRuns: data?.failedJobRuns ?? [],
              latestJobRuns: data?.latestJobRuns ?? [],
            });
            setReadAtMs(Date.now());
          };
        },
        invalidate,
      ),
    [client, refresh],
  );

  const refreshStorage = React.useCallback(
    (invalidate = false) =>
      refresh.run(
        "opsStorage",
        async () => {
          const { data, error } = await client
            .query(operationsStorageQuery, {})
            .toPromise();
          if (error) throw error;
          return () =>
            setStorage((data?.storageRoots ?? []) as OpsStorageRoot[]);
        },
        invalidate,
      ),
    [client, refresh],
  );

  const refreshCatalog = React.useCallback(
    (invalidate = false) =>
      refresh.run(
        "opsCatalog",
        async () => {
          const listed = await client
            .query(operationsCatalogSourcesQuery, {
              limit: OPS_CATALOG_SOURCES_LIMIT,
            })
            .toPromise();
          if (listed.error) throw listed.error;
          const rows = (listed.data?.catalogSources?.items ??
            []) as CatalogSourceRow[];
          const capped = Boolean(listed.data?.catalogSources?.nextCursor);
          if (rows.length === 0) {
            return () => setCatalog({ sources: [], capped });
          }
          // One request for every listed source, not one per source.
          const compared = await client
            .query(
              operationsCatalogComparisonsQuery(rows.length),
              Object.fromEntries(
                rows.map((row, index) => [`s${index}`, row.id]),
              ),
            )
            .toPromise();
          if (compared.error) throw compared.error;
          const sources = rows.map((row, index): OpsCatalogSource => ({
            ...row,
            comparison: compared.data?.[`s${index}`]?.comparison ?? null,
          }));
          return () => setCatalog({ sources, capped });
        },
        invalidate,
      ),
    [client, refresh],
  );

  const refreshOperations = React.useCallback(
    async (invalidate = false) => {
      await Promise.all([
        refreshJobs(invalidate),
        refreshStorage(invalidate),
        canReadCatalog ? refreshCatalog(invalidate) : Promise.resolve(),
      ]);
    },
    [canReadCatalog, refreshCatalog, refreshJobs, refreshStorage],
  );

  const retry = React.useCallback(
    (part: OperationsPart) => {
      switch (part) {
        case "attention":
          return void refreshOverview(true);
        case "jobs":
          return void refreshJobs(true);
        case "storage":
          return void refreshStorage(true);
        case "catalog":
          return void refreshCatalog(true);
      }
    },
    [refreshCatalog, refreshJobs, refreshOverview, refreshStorage],
  );

  const refreshBlock = React.useCallback(() => {
    void refreshOverview(true);
    void refreshOperations(true);
  }, [refreshOperations, refreshOverview]);

  const attention = React.useMemo(
    () =>
      overview
        ? {
            pendingImports: overview.pendingImports,
            pendingRequests: overview.pendingRequestCount,
            manualImports: overview.activityImportCount,
          }
        : null,
    [overview],
  );

  const queue = React.useMemo(
    () =>
      buildOpsQueue({
        attention,
        jobs,
        storage,
        catalog: canReadCatalog ? catalog : null,
        isFacetVisible: isVisible,
      }),
    [attention, canReadCatalog, catalog, isVisible, jobs, storage],
  );
  const running = React.useMemo(
    () => buildOpsRunning(jobs, storage, readAtMs),
    [jobs, readAtMs, storage],
  );
  const coverage = React.useMemo(
    () => buildOpsCoverage(jobs, visibleFacets),
    [jobs, visibleFacets],
  );

  const parts = {
    attention: panels[PART_PANEL.attention],
    jobs: panels[PART_PANEL.jobs],
    storage: panels[PART_PANEL.storage],
    ...(canReadCatalog ? { catalog: panels[PART_PANEL.catalog] } : {}),
  };

  return {
    refreshOperations,
    attention: React.useMemo(() => opsAttention(queue), [queue]),
    element: (
      <OperationsCenter
        queue={queue}
        running={running}
        coverage={coverage}
        parts={parts}
        catalogSourcesChecked={
          canReadCatalog && catalog?.capped ? catalog.sources.length : null
        }
        onRetry={retry}
        onRefresh={refreshBlock}
      />
    ),
  };
}
