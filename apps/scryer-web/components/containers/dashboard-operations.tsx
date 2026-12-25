import * as React from "react";
import type { Client } from "urql";

import {
  OperationsCenter,
  type OperationsPart,
} from "@/components/views/dashboard/operations-center";
import { useFacets } from "@/lib/facets/use-facets";
import {
  operationsActivityQuery,
  operationsCatalogSourcesQuery,
  operationsSystemQuery,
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
  opsCatalogFromPage,
  opsReads,
  type OpsActivityData,
  type OpsCatalogData,
  type OpsStorageRoot,
  type OpsSystemData,
} from "@/lib/utils/operations-center";
import { APP_PERMISSIONS, hasAnyAppPermission } from "@/lib/utils/permissions";

type DashboardRefresh = ReturnType<typeof createDashboardRefresh>;

const PART_PANEL: Readonly<Record<OperationsPart, DashboardPanelKey>> = {
  attention: "overview",
  jobs: "opsJobs",
  system: "opsSystem",
  storage: "storage",
  catalog: "opsCatalog",
};

/**
 * The operations block's reads and model. Its queue shares the dashboard's
 * overview read (the badge counts the page already holds) and its root
 * folders (the storage read the page already makes), and adds up to three
 * reads of its own: the job activity, for everyone, and one each for what
 * system settings and catalog settings management guard, made only with
 * that permission. Each is published and retried independently through the
 * dashboard's refresh, so a failed read costs only its part of the block.
 */
export function useDashboardOperations({
  client,
  refresh,
  panels,
  overview,
  refreshOverview,
  storageRoots,
  refreshStorage,
}: {
  client: Client;
  refresh: DashboardRefresh;
  panels: DashboardPanelStates;
  overview: DashboardOverview | null;
  refreshOverview: (invalidate?: boolean) => Promise<void>;
  /** The root folders the dashboard already reads for its storage panel. */
  storageRoots: readonly OpsStorageRoot[];
  refreshStorage: (invalidate?: boolean) => Promise<void>;
}) {
  const { user } = useAuth();
  const { ids: visibleFacets, isVisible } = useFacets();
  // A read a permission guards is absent for anyone without it, rather than
  // a refused request.
  const canReadSystem = hasAnyAppPermission(user, [
    APP_PERMISSIONS.manageSystemSettings,
  ]);
  const canReadCatalog = hasAnyAppPermission(user, [
    APP_PERMISSIONS.manageCatalogSettings,
  ]);
  const reads = React.useMemo(
    () =>
      opsReads({
        manageSystemSettings: canReadSystem,
        manageCatalogSettings: canReadCatalog,
      }),
    [canReadCatalog, canReadSystem],
  );
  const readsSystem = reads.includes("system");
  const readsCatalog = reads.includes("catalog");

  const [activity, setActivity] = React.useState<OpsActivityData | null>(null);
  const [system, setSystem] = React.useState<OpsSystemData | null>(null);
  const [catalog, setCatalog] = React.useState<OpsCatalogData | null>(null);
  // The clock the stalled check reads: moved on by each read of the
  // activity, never during render.
  const [readAtMs, setReadAtMs] = React.useState(() => Date.now());

  const refreshActivity = React.useCallback(
    (invalidate = false) =>
      refresh.run(
        "opsJobs",
        async () => {
          const { data, error } = await client
            .query(operationsActivityQuery, {
              failedLimit: OPS_FAILED_JOBS_LIMIT,
            })
            .toPromise();
          if (error) throw error;
          return () => {
            setActivity({
              activeJobRuns: data?.activeJobRuns ?? [],
              failedJobRuns: data?.failedJobRuns ?? [],
            });
            setReadAtMs(Date.now());
          };
        },
        invalidate,
      ),
    [client, refresh],
  );

  const refreshSystem = React.useCallback(
    (invalidate = false) =>
      refresh.run(
        "opsSystem",
        async () => {
          const { data, error } = await client
            .query(operationsSystemQuery, {})
            .toPromise();
          if (error) throw error;
          return () =>
            setSystem({
              services: data?.services ?? [],
              latestJobRuns: data?.latestJobRuns ?? [],
              completedScanRuns: data?.latestCompletedLibraryScanRuns ?? [],
            });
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
          // One request and one field for every listed source.
          const { data, error } = await client
            .query(operationsCatalogSourcesQuery, {
              limit: OPS_CATALOG_SOURCES_LIMIT + 1,
            })
            .toPromise();
          if (error) throw error;
          const read = opsCatalogFromPage(data?.catalogSources);
          return () => setCatalog(read);
        },
        invalidate,
      ),
    [client, refresh],
  );

  const refreshOperations = React.useCallback(
    async (invalidate = false) => {
      await Promise.all([
        refreshActivity(invalidate),
        readsSystem ? refreshSystem(invalidate) : Promise.resolve(),
        readsCatalog ? refreshCatalog(invalidate) : Promise.resolve(),
      ]);
    },
    [readsCatalog, readsSystem, refreshActivity, refreshCatalog, refreshSystem],
  );

  const retry = React.useCallback(
    (part: OperationsPart) => {
      switch (part) {
        case "attention":
          return void refreshOverview(true);
        case "jobs":
          return void refreshActivity(true);
        case "system":
          return void refreshSystem(true);
        case "storage":
          return void refreshStorage(true);
        case "catalog":
          return void refreshCatalog(true);
      }
    },
    [
      refreshActivity,
      refreshCatalog,
      refreshOverview,
      refreshStorage,
      refreshSystem,
    ],
  );

  const refreshBlock = React.useCallback(() => {
    void refreshOverview(true);
    void refreshStorage(true);
    void refreshOperations(true);
  }, [refreshOperations, refreshOverview, refreshStorage]);

  // The roots count only once the dashboard's read of them has answered.
  const storage = panels.storage.ready ? storageRoots : null;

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
        activity,
        system: readsSystem ? system : null,
        storage,
        catalog: readsCatalog ? catalog : null,
        isFacetVisible: isVisible,
      }),
    [
      activity,
      attention,
      catalog,
      isVisible,
      readsCatalog,
      readsSystem,
      storage,
      system,
    ],
  );
  const running = React.useMemo(
    () =>
      buildOpsRunning(activity, readsSystem ? system : null, storage, readAtMs),
    [activity, readAtMs, readsSystem, storage, system],
  );
  const coverage = React.useMemo(
    () => buildOpsCoverage(readsSystem ? system : null, visibleFacets),
    [readsSystem, system, visibleFacets],
  );

  const parts = {
    attention: panels[PART_PANEL.attention],
    jobs: panels[PART_PANEL.jobs],
    storage: panels[PART_PANEL.storage],
    ...(readsSystem ? { system: panels[PART_PANEL.system] } : {}),
    ...(readsCatalog ? { catalog: panels[PART_PANEL.catalog] } : {}),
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
          readsCatalog && catalog?.capped ? catalog.sources.length : null
        }
        onRetry={retry}
        onRefresh={refreshBlock}
      />
    ),
  };
}
